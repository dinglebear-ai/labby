use std::sync::Arc;

use axum::Router;
use axum::body::Body;
use axum::http::{Request, Response, StatusCode};
use axum::routing::{get, post};
use labby_runtime::mcp_extensions::{
    ExtensionSwitch, McpExtensionsPreferences, PreviousSwitches, install, restore,
};
use serde_json::Value;
use tower::ServiceExt as _;

use super::*;
use crate::authorize::tests::{
    test_auth_state_with_mock_google, test_auth_state_with_registered_client,
};
use crate::dpop::ProofKey;
use crate::middleware::AuthLayer;
use crate::routes::router;
use crate::sqlite::dpop::DpopBoundStep;
use crate::util::now_unix;

const TOKEN_URL: &str = "https://lab.example.com/token";
const MCP_URL: &str = "https://lab.example.com/mcp";
const REDIRECT: &str = "http://127.0.0.1:7777/callback";

/// The switch is one for the process, so tests that set it take turns.
static SWITCH: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

pub(crate) struct Switched {
    previous: PreviousSwitches,
    _turn: tokio::sync::MutexGuard<'static, ()>,
}

impl Switched {
    pub(crate) async fn to(on: bool) -> Self {
        let turn = SWITCH.lock().await;
        Self {
            previous: set(on),
            _turn: turn,
        }
    }
}

impl Drop for Switched {
    fn drop(&mut self) {
        restore(self.previous.clone());
    }
}

pub(crate) fn set(on: bool) -> PreviousSwitches {
    install(&McpExtensionsPreferences {
        dpop: ExtensionSwitch { enabled: Some(on) },
        ..Default::default()
    })
}

fn key(seed: u8) -> ProofKey {
    ProofKey::from_scalar(&[seed; 32]).unwrap()
}

fn token_proof(key: &ProofKey) -> String {
    key.prove("POST", TOKEN_URL, None, None).unwrap()
}

async fn seed_code(state: &AuthState, code: &str, client_id: &str) {
    state
        .store
        .insert_auth_code(crate::types::AuthorizationCodeRow {
            code: code.into(),
            client_id: client_id.into(),
            subject: "subject".into(),
            redirect_uri: REDIRECT.into(),
            resource: MCP_URL.into(),
            scope: "lab".into(),
            code_challenge: "iMnq5o6zALKXGivsnlom_0F5_WYda32GHkxlV7mq7hQ".into(),
            code_challenge_method: "S256".into(),
            provider_refresh_token: None,
            created_at: now_unix(),
            expires_at: now_unix() + 600,
        })
        .await
        .unwrap();
}

/// A state whose Google credential answers refreshes from its own record.
async fn state() -> AuthState {
    let state = test_auth_state_with_registered_client().await;
    state
        .store
        .upsert_google_provider_credential("subject", Some("user@example.com"), "provider-refresh")
        .await
        .unwrap();
    state
        .store
        .replace_google_provider_token_bundle_if_generation(
            crate::types::GoogleProviderCredentialUpdate {
                subject: "subject".into(),
                email: Some("user@example.com".into()),
                client_id: "client-id".into(),
                granted_scopes: Vec::new(),
                access_token: "google-access".into(),
                refresh_token: "provider-refresh".into(),
                token_received_at: now_unix(),
                access_token_expires_at: now_unix() + 3600,
                issuer: None,
                refreshed: true,
                scope_upgraded: false,
            },
            state
                .store
                .find_google_provider_credential("subject")
                .await
                .unwrap()
                .unwrap()
                .generation,
            state.store.google_provider_fence_epoch().await.unwrap(),
        )
        .await
        .unwrap();
    state
}

async fn token_request(
    state: &AuthState,
    fields: &[(&str, &str)],
    proofs: &[String],
) -> (StatusCode, Value) {
    let body = url::form_urlencoded::Serializer::new(String::new())
        .extend_pairs(fields)
        .finish();
    let mut request = Request::builder()
        .method("POST")
        .uri("/token")
        .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded");
    for proof in proofs {
        request = request.header("DPoP", proof);
    }
    let response = router(state.clone())
        .oneshot(request.body(Body::from(body)).unwrap())
        .await
        .unwrap();
    let status = response.status();
    (status, json(response).await)
}

async fn json(response: Response<Body>) -> Value {
    let bytes = axum::body::to_bytes(response.into_body(), 64 * 1024)
        .await
        .unwrap();
    serde_json::from_slice(&bytes).unwrap()
}

async fn redeem(state: &AuthState, code: &str, proofs: &[String]) -> (StatusCode, Value) {
    let fields = [
        ("grant_type", "authorization_code"),
        ("code", code),
        ("client_id", "client"),
        ("redirect_uri", REDIRECT),
        ("code_verifier", "verifier"),
    ];
    token_request(state, &fields, proofs).await
}

async fn refresh(state: &AuthState, token: &str, proofs: &[String]) -> (StatusCode, Value) {
    let fields = [
        ("grant_type", "refresh_token"),
        ("refresh_token", token),
        ("client_id", "client"),
    ];
    token_request(state, &fields, proofs).await
}

fn text<'a>(body: &'a Value, name: &str) -> &'a str {
    body[name].as_str().unwrap_or_default()
}

fn bound_to(body: &Value) -> Option<String> {
    jsonwebtoken::dangerous::insecure_decode::<AccessClaims>(text(body, "access_token"))
        .unwrap()
        .claims
        .cnf
        .map(|cnf| cnf.jkt)
}

/// A server with the same shape as Labby: one route nested below `/mcp`.
async fn call(
    state: &AuthState,
    path: &str,
    authorization: &str,
    proofs: &[String],
) -> (StatusCode, Vec<String>) {
    let layer = AuthLayer::from_state(Arc::new(state.clone()))
        .with_resource_url(Some(MCP_URL.into()))
        .with_static_token(Some("static-token".into()));
    let app = Router::new()
        .nest(
            "/mcp",
            Router::new()
                .route("/", post(|| async { "ok" }))
                .route("/deep", get(|| async { "ok" }).post(|| async { "ok" })),
        )
        .layer(layer.clone())
        .nest(
            "/outer",
            Router::new()
                .route("/inner", post(|| async { "ok" }))
                .layer(layer),
        );
    let mut request = Request::builder().method("POST").uri(path);
    if !authorization.is_empty() {
        request = request.header(header::AUTHORIZATION, authorization);
    }
    for proof in proofs {
        request = request.header("DPoP", proof);
    }
    let response = app
        .oneshot(request.body(Body::empty()).unwrap())
        .await
        .unwrap();
    let challenges = response
        .headers()
        .get_all(header::WWW_AUTHENTICATE)
        .iter()
        .map(|value| value.to_str().unwrap().to_owned())
        .collect();
    (response.status(), challenges)
}

#[tokio::test]
async fn while_off_proofs_change_nothing() {
    let _off = Switched::to(false).await;
    let state = state().await;
    seed_code(&state, "code", "client").await;
    let (status, body) = redeem(&state, "code", &["not even a proof".into()]).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(text(&body, "token_type"), "Bearer");
    assert_eq!(bound_to(&body), None);

    let bearer = format!("Bearer {}", text(&body, "access_token"));
    assert_eq!(call(&state, "/mcp", &bearer, &[]).await.0, StatusCode::OK);
    let (status, challenges) = call(&state, "/mcp", "", &[]).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(challenges.len(), 1);
    for path in [
        "/.well-known/oauth-authorization-server",
        "/.well-known/oauth-protected-resource",
    ] {
        let response = router(state.clone())
            .oneshot(Request::get(path).body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert!(
            json(response)
                .await
                .get("dpop_signing_alg_values_supported")
                .is_none()
        );
    }
}

#[tokio::test]
async fn while_on_both_documents_and_the_challenge_name_the_same_algorithms() {
    let _on = Switched::to(true).await;
    let state = state().await;
    for path in [
        "/.well-known/oauth-authorization-server",
        "/.well-known/oauth-protected-resource",
    ] {
        let response = router(state.clone())
            .oneshot(Request::get(path).body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(
            json(response).await["dpop_signing_alg_values_supported"],
            serde_json::json!(["ES256"])
        );
    }
    let (_, challenges) = call(&state, "/mcp", "", &[]).await;
    let [bearer, dpop] = challenges.as_slice() else {
        unreachable!("{challenges:?}")
    };
    let parameters = bearer.strip_prefix("Bearer ").unwrap();
    assert_eq!(*dpop, format!("DPoP algs=\"ES256\", {parameters}"));
    assert!(parameters.contains("resource_metadata=") && parameters.contains("scope="));
}

#[tokio::test]
async fn a_client_without_proofs_keeps_its_bearer_tokens_while_on() {
    let _on = Switched::to(true).await;
    let state = state().await;
    seed_code(&state, "code", "client").await;
    let (status, body) = redeem(&state, "code", &[]).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(text(&body, "token_type"), "Bearer");
    let bearer = format!("Bearer {}", text(&body, "access_token"));
    assert_eq!(call(&state, "/mcp", &bearer, &[]).await.0, StatusCode::OK);
    assert_eq!(
        call(&state, "/mcp", "Bearer static-token", &[]).await.0,
        StatusCode::OK
    );
    let (status, body) = refresh(&state, text(&body, "refresh_token"), &[]).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(bound_to(&body), None);
}

#[tokio::test]
async fn a_bound_token_needs_its_own_key_for_every_request() {
    let _on = Switched::to(true).await;
    let state = state().await;
    seed_code(&state, "code", "client").await;
    let (mine, other) = (key(1), key(2));
    let (status, body) = redeem(&state, "code", &[token_proof(&mine)]).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(text(&body, "token_type"), "DPoP");
    assert_eq!(bound_to(&body), Some(mine.thumbprint()));

    let token = text(&body, "access_token");
    let dpop = format!("DPoP {token}");
    let prove = |key: &ProofKey, url: &str| key.prove("POST", url, Some(token), None).unwrap();
    let good = prove(&mine, MCP_URL);
    assert_eq!(
        call(&state, "/mcp?a=b", &dpop, std::slice::from_ref(&good))
            .await
            .0,
        StatusCode::OK
    );
    // The address the client used counts, not the one a nested router sees.
    for path in ["/mcp/deep", "/outer/inner"] {
        let proof = prove(&mine, &format!("https://lab.example.com{path}"));
        assert_eq!(call(&state, path, &dpop, &[proof]).await.0, StatusCode::OK);
    }

    let refused = [
        (format!("Bearer {token}"), vec![], "invalid_token"),
        (
            format!("Bearer {token}"),
            vec![prove(&mine, MCP_URL)],
            "invalid_token",
        ),
        (dpop.clone(), vec![], "invalid_dpop_proof"),
        (dpop.clone(), vec![good], "invalid_dpop_proof"),
        (
            dpop.clone(),
            vec![prove(&other, MCP_URL)],
            "invalid_dpop_proof",
        ),
        (
            dpop.clone(),
            vec![prove(&mine, MCP_URL), prove(&mine, MCP_URL)],
            "invalid_dpop_proof",
        ),
        (
            dpop.clone(),
            vec![mine.prove("POST", MCP_URL, None, None).unwrap()],
            "invalid_dpop_proof",
        ),
        (
            "DPoP static-token".into(),
            vec![prove(&mine, MCP_URL)],
            "invalid_token",
        ),
    ];
    for (index, (authorization, proofs, error)) in refused.iter().enumerate() {
        let (status, challenges) = call(&state, "/mcp", authorization, proofs).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "case {index}");
        assert!(
            challenges[1].starts_with(&format!("DPoP error=\"{error}\"")),
            "case {index}: {challenges:?}"
        );
    }
}

#[tokio::test]
async fn a_bearer_token_is_not_taken_with_the_dpop_scheme() {
    let _on = Switched::to(true).await;
    let state = state().await;
    seed_code(&state, "code", "client").await;
    let (_, body) = redeem(&state, "code", &[]).await;
    let token = text(&body, "access_token");
    let proof = key(1).prove("POST", MCP_URL, Some(token), None).unwrap();
    let (status, _) = call(&state, "/mcp", &format!("DPoP {token}"), &[proof]).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn refreshes_keep_the_key_even_after_the_setting_is_turned_off() {
    let _on = Switched::to(true).await;
    let state = state().await;
    seed_code(&state, "code", "client").await;
    let (mine, other) = (key(1), key(2));
    let (_, body) = redeem(&state, "code", &[token_proof(&mine)]).await;
    let first = text(&body, "refresh_token").to_owned();

    drop(set(false));
    let (status, body) = refresh(&state, &first, &[]).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(text(&body, "error"), "invalid_dpop_proof");
    let (status, body) = refresh(&state, &first, &[token_proof(&other)]).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(text(&body, "error"), "invalid_grant");

    let (status, renewed) = refresh(&state, &first, &[token_proof(&mine)]).await;
    assert_eq!(status, StatusCode::OK, "{renewed}");
    assert_eq!(text(&renewed, "token_type"), "DPoP");
    assert_eq!(bound_to(&renewed), Some(mine.thumbprint()));

    // A retry of the same refresh gets the same answer, but only with the key.
    for proofs in [vec![], vec![token_proof(&other)]] {
        let (status, _) = refresh(&state, &first, &proofs).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
    }
    let (status, again) = refresh(&state, &first, &[token_proof(&mine)]).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(again["access_token"], renewed["access_token"]);

    // Rotation handed the key on.
    let second = text(&renewed, "refresh_token");
    assert_eq!(
        refresh(&state, second, &[]).await.0,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        refresh(&state, second, &[token_proof(&mine)]).await.0,
        StatusCode::OK
    );

    // The access token does not turn into a bearer token either.
    let token = text(&renewed, "access_token");
    let (status, challenges) = call(&state, "/mcp", &format!("Bearer {token}"), &[]).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(challenges.len(), 2);
    let proof = mine.prove("POST", MCP_URL, Some(token), None).unwrap();
    assert_eq!(
        call(&state, "/mcp", &format!("DPoP {token}"), &[proof])
            .await
            .0,
        StatusCode::OK
    );
}

#[tokio::test]
async fn a_client_that_starts_to_send_proofs_gets_its_grant_tied() {
    let _on = Switched::to(true).await;
    let state = state().await;
    seed_code(&state, "code", "client").await;
    let (_, body) = redeem(&state, "code", &[]).await;
    let (status, body) = refresh(
        &state,
        text(&body, "refresh_token"),
        &[token_proof(&key(1))],
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(bound_to(&body), Some(key(1).thumbprint()));
    let (status, _) = refresh(&state, text(&body, "refresh_token"), &[]).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn a_bad_proof_refuses_the_token_request_and_spends_nothing() {
    let _on = Switched::to(true).await;
    let state = state().await;
    seed_code(&state, "code", "client").await;
    let mine = key(1);
    let wrong_address = mine.prove("POST", MCP_URL, None, None).unwrap();
    for proofs in [
        vec!["garbage".into()],
        vec![wrong_address],
        vec![token_proof(&mine), token_proof(&mine)],
    ] {
        let (status, body) = redeem(&state, "code", &proofs).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(text(&body, "error"), "invalid_dpop_proof");
    }
    let proof = token_proof(&mine);
    let used = std::slice::from_ref(&proof);
    assert_eq!(redeem(&state, "code", used).await.0, StatusCode::OK);
    seed_code(&state, "second", "client").await;
    assert_eq!(
        redeem(&state, "second", used).await.0,
        StatusCode::BAD_REQUEST
    );
}

#[tokio::test]
async fn a_code_asked_for_with_a_key_needs_that_key() {
    let _on = Switched::to(true).await;
    let state = test_auth_state_with_mock_google().await;
    let mine = key(1);
    let app = router(state.clone()).layer(axum::extract::connect_info::MockConnectInfo(
        std::net::SocketAddr::from(([127, 0, 0, 1], 4242)),
    ));
    let authorize = |jkt: &str| {
        let query = url::form_urlencoded::Serializer::new(String::new())
            .extend_pairs([
                ("response_type", "code"),
                ("client_id", "client"),
                ("redirect_uri", REDIRECT),
                ("state", "s"),
                ("resource", MCP_URL),
                ("scope", "lab"),
                (
                    "code_challenge",
                    "iMnq5o6zALKXGivsnlom_0F5_WYda32GHkxlV7mq7hQ",
                ),
                ("code_challenge_method", "S256"),
                ("dpop_jkt", jkt),
            ])
            .finish();
        let request = Request::get(format!("/authorize?{query}"));
        app.clone().oneshot(request.body(Body::empty()).unwrap())
    };
    let location = |response: &Response<Body>| {
        url::Url::parse(response.headers()[header::LOCATION].to_str().unwrap()).unwrap()
    };
    let parameter = |url: &url::Url, name: &str| {
        url.query_pairs()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.into_owned())
    };
    let refused = location(&authorize("not-a-thumbprint").await.unwrap());
    assert_eq!(
        parameter(&refused, "error").as_deref(),
        Some("invalid_request")
    );
    let provider = location(&authorize(&mine.thumbprint()).await.unwrap());
    let pending = parameter(&provider, "state").unwrap();
    assert_eq!(
        state
            .store
            .dpop_step_key(DpopBoundStep::Request(&pending))
            .await
            .unwrap(),
        Some(mine.thumbprint())
    );

    // The mocked provider answers for this state only.
    state
        .store
        .bind_dpop_step(
            DpopBoundStep::Request("good-state"),
            &mine.thumbprint(),
            now_unix() + 300,
        )
        .await
        .unwrap();
    let response = app
        .clone()
        .oneshot(
            Request::get("/auth/google/callback?state=good-state&code=upstream-code")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let code = parameter(&location(&response), "code").unwrap();
    let (status, body) = redeem(&state, &code, &[]).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(text(&body, "error"), "invalid_dpop_proof");
    let (status, body) = redeem(&state, &code, &[token_proof(&key(2))]).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(text(&body, "error"), "invalid_grant");
}

#[tokio::test]
async fn a_client_registered_as_dpop_only_cannot_get_a_bearer_token() {
    let _on = Switched::to(true).await;
    let state = state().await;
    let app = router(state.clone()).layer(axum::extract::connect_info::MockConnectInfo(
        std::net::SocketAddr::from(([127, 0, 0, 1], 4242)),
    ));
    let response = app
        .oneshot(
            Request::post("/register")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    serde_json::json!({
                        "redirect_uris": [REDIRECT], "dpop_bound_access_tokens": true
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    let client = json(response).await;
    assert_eq!(client["dpop_bound_access_tokens"], true);
    let client_id = text(&client, "client_id");
    seed_code(&state, "code", client_id).await;
    let fields = [
        ("grant_type", "authorization_code"),
        ("code", "code"),
        ("client_id", client_id),
        ("redirect_uri", REDIRECT),
        ("code_verifier", "verifier"),
    ];
    // The registration holds after the setting is turned off.
    drop(set(false));
    let (status, body) = token_request(&state, &fields, &[]).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(text(&body, "error"), "invalid_dpop_proof");
    let (status, body) = token_request(&state, &fields, &[token_proof(&key(1))]).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(text(&body, "token_type"), "DPoP");
}

#[tokio::test]
async fn cleanup_keeps_a_binding_longer_than_its_step() {
    let state = test_auth_state_with_registered_client().await;
    let step = DpopBoundStep::Code("code");
    state
        .store
        .bind_dpop_step(step, "jkt", now_unix() - 1)
        .await
        .unwrap();
    state.store.cleanup_expired().await.unwrap();
    assert!(state.store.dpop_step_key(step).await.unwrap().is_some());
    let old = DpopBoundStep::Code("old");
    state
        .store
        .bind_dpop_step(old, "jkt", now_unix() - 2 * 60 * 60)
        .await
        .unwrap();
    state.store.cleanup_expired().await.unwrap();
    assert!(state.store.dpop_step_key(old).await.unwrap().is_none());
}

#[tokio::test]
async fn a_client_that_may_also_come_without_a_credential_gets_its_refresh_token_tied() {
    let _on = Switched::to(true).await;
    let state = state().await;
    let (signing_key, jwks) = crate::token::tests::assertion_key();
    let client_id = "https://client.example/metadata.json";
    let client = crate::types::RegisteredClient {
        client_id: client_id.into(),
        redirect_uris: vec![REDIRECT.into()],
        created_at: now_unix(),
        token_endpoint_auth_method: "private_key_jwt".into(),
        token_endpoint_auth_methods: vec!["none".into(), "private_key_jwt".into()],
        jwks: Some(jwks),
        jwks_uri: None,
        dpop_bound_access_tokens: false,
    };
    state.store.register_client(client.clone()).await.unwrap();
    state
        .cimd_cache
        .insert(client_id.into(), (client, now_unix() + 600));
    seed_code(&state, "code", client_id).await;
    let assertion = crate::token::tests::sign_assertion(
        &signing_key,
        &serde_json::json!({
            "iss": client_id, "sub": client_id, "aud": TOKEN_URL,
            "iat": now_unix(), "exp": now_unix() + 300, "jti": "one",
        }),
        None,
    );
    let fields = [
        ("grant_type", "authorization_code"),
        ("code", "code"),
        ("client_id", client_id),
        ("redirect_uri", REDIRECT),
        ("code_verifier", "verifier"),
        (
            "client_assertion_type",
            "urn:ietf:params:oauth:client-assertion-type:jwt-bearer",
        ),
        ("client_assertion", &assertion),
    ];
    let (status, body) = token_request(&state, &fields, &[token_proof(&key(1))]).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    // A thief has only the refresh token, and a key of their own.
    let stolen = [
        ("grant_type", "refresh_token"),
        ("refresh_token", text(&body, "refresh_token")),
        ("client_id", client_id),
    ];
    for proofs in [vec![], vec![token_proof(&key(2))]] {
        let (status, _) = token_request(&state, &stolen, &proofs).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
    }
    let (status, _) = token_request(&state, &stolen, &[token_proof(&key(1))]).await;
    assert_eq!(status, StatusCode::OK);
}

#[tokio::test]
async fn a_refresh_that_fails_ties_nothing() {
    let _on = Switched::to(true).await;
    // This one's Google credential has to be refreshed, which fails.
    let state = test_auth_state_with_registered_client().await;
    state
        .store
        .upsert_google_provider_credential("subject", Some("user@example.com"), "provider-refresh")
        .await
        .unwrap();
    state
        .store
        .upsert_refresh_token(crate::types::RefreshTokenRow {
            refresh_token: "refresh".into(),
            client_id: "client".into(),
            subject: "subject".into(),
            resource: MCP_URL.into(),
            scope: "lab".into(),
            provider_refresh_token: None,
            created_at: now_unix(),
            expires_at: now_unix() + 600,
        })
        .await
        .unwrap();
    let (status, _) = refresh(&state, "refresh", &[token_proof(&key(1))]).await;
    assert_ne!(status, StatusCode::OK);
    let tied = state.store.refresh_token_dpop_key("refresh").await.unwrap();
    assert_eq!(tied, None);
}

//! Labby as a client of a server that binds tokens, over real HTTP.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use axum::extract::State;
use axum::http::{HeaderMap as Headers, Method, StatusCode, Uri};
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::{any, get, post};
use axum::{Json, Router};
use rmcp::transport::auth::CredentialStore as _;
use serde_json::json;

use super::*;
use crate::dpop::server::tests::{Switched, set};
use crate::dpop::{ProofTarget, VerifiedProof, verify_proof};
use crate::sqlite::SqliteStore;
use crate::upstream::encryption::load_key;
use crate::upstream::manager::UpstreamOauthManager;
use crate::upstream::store::SqliteCredentialStore;

/// What the server does, and what it has seen.
#[derive(Default)]
struct Seen {
    /// Another server on this host takes DPoP.
    neighbor: bool,
    /// Its metadata cannot be had for now.
    broken: AtomicBool,
    base: String,
    resource_silent: bool,
    challenges: bool,
    bearer_only_answer: bool,
    wants_nonce: bool,
    binds: Mutex<Option<String>>,
    token_proofs: AtomicUsize,
    token_requests: AtomicUsize,
    mcp_requests: AtomicUsize,
    refuse: AtomicBool,
}

fn proof(
    seen: &Seen,
    headers: &Headers,
    method: &str,
    path: &str,
    token: Option<&str>,
) -> Option<VerifiedProof> {
    let proof = headers.get(PROOF_HEADER)?.to_str().unwrap();
    Some(
        verify_proof(
            proof,
            ProofTarget {
                method,
                uris: &[format!("{}{path}", seen.base)],
                access_token: token,
            },
        )
        .unwrap(),
    )
}

fn claims(headers: &Headers) -> serde_json::Value {
    use base64::Engine as _;
    let proof = headers[PROOF_HEADER].to_str().unwrap();
    let claims = proof.split('.').nth(1).unwrap();
    serde_json::from_slice(
        &base64::engine::general_purpose::URL_SAFE_NO_PAD
            .decode(claims)
            .unwrap(),
    )
    .unwrap()
}

async fn token(State(seen): State<Arc<Seen>>, headers: Headers, body: String) -> Response {
    let round = seen.token_requests.fetch_add(1, Ordering::SeqCst);
    let proof = proof(&seen, &headers, "POST", "/token", None);
    if proof.is_some() && seen.wants_nonce && claims(&headers)["nonce"] != "as-nonce" {
        return (
            StatusCode::BAD_REQUEST,
            [("dpop-nonce", "as-nonce")],
            Json(json!({"error": "use_dpop_nonce"})),
        )
            .into_response();
    }
    let renews = body.contains("grant_type=refresh_token");
    let mut binds = seen.binds.lock().unwrap();
    let kind = match proof {
        Some(proof) => {
            seen.token_proofs.fetch_add(1, Ordering::SeqCst);
            if renews {
                assert_eq!(binds.as_deref(), Some(proof.thumbprint.as_str()));
            }
            *binds = (!seen.bearer_only_answer).then_some(proof.thumbprint);
            if seen.bearer_only_answer {
                "Bearer"
            } else {
                "DPoP"
            }
        }
        None => "Bearer",
    };
    Json(json!({
        "access_token": format!("{}-access-{round}", seen.base),
        "refresh_token": format!("{}-refresh-{round}", seen.base),
        "token_type": kind,
        "expires_in": 3600,
        "scope": "read",
    }))
    .into_response()
}

async fn mcp(
    State(seen): State<Arc<Seen>>,
    method: Method,
    uri: Uri,
    headers: Headers,
) -> Response {
    let sent = headers
        .get("authorization")
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.split_once(' '))
        .map(|(scheme, token)| (scheme.to_owned(), token.to_owned()));
    // Discovery also looks here, without a token.
    let Some((scheme, token)) = sent else {
        if seen.broken.load(Ordering::SeqCst) {
            return StatusCode::TOO_MANY_REQUESTS.into_response();
        }
        let challenge = if seen.challenges {
            "Bearer scope=\"read\", DPoP algs=\"PS256 ES256\""
        } else {
            "Bearer scope=\"read\""
        };
        return (StatusCode::UNAUTHORIZED, [("www-authenticate", challenge)]).into_response();
    };
    seen.mcp_requests.fetch_add(1, Ordering::SeqCst);
    if seen.refuse.load(Ordering::SeqCst) {
        return (
            StatusCode::UNAUTHORIZED,
            [("www-authenticate", "DPoP error=\"invalid_token\"")],
        )
            .into_response();
    }
    if scheme == "DPoP" {
        let target = headers[PROOF_HEADER].to_str().unwrap();
        let named = ProofTarget {
            method: method.as_str(),
            uris: &[format!("{}{}", seen.base, uri.path())],
            access_token: Some(&token),
        };
        let Ok(proof) = verify_proof(target, named) else {
            return (
                StatusCode::UNAUTHORIZED,
                [("www-authenticate", "DPoP error=\"invalid_dpop_proof\"")],
            )
                .into_response();
        };
        assert_eq!(
            seen.binds.lock().unwrap().as_deref(),
            Some(proof.thumbprint.as_str())
        );
        if seen.wants_nonce && claims(&headers)["nonce"] != "rs-nonce" {
            return (
                StatusCode::UNAUTHORIZED,
                [
                    (
                        "www-authenticate",
                        "Bearer, DPoP error=\"use_dpop_nonce\", algs=\"ES256\"",
                    ),
                    ("dpop-nonce", "rs-nonce"),
                ],
            )
                .into_response();
        }
    }
    scheme.into_response()
}

struct Fixture {
    _directory: tempfile::TempDir,
    db: SqliteStore,
    seen: Arc<Seen>,
    manager: UpstreamOauthManager,
}

async fn fixture(mut seen: Seen) -> Fixture {
    drop(rustls::crypto::ring::default_provider().install_default());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    seen.base = format!("http://{}", listener.local_addr().unwrap());
    let seen = Arc::new(seen);
    let mut resource = json!({
        "resource": format!("{}/mcp", seen.base),
        "authorization_servers": [seen.base],
    });
    if !seen.resource_silent {
        resource["dpop_signing_alg_values_supported"] = json!(["ES256"]);
    }
    let server = json!({
        "issuer": seen.base,
        "authorization_endpoint": format!("{}/authorize", seen.base),
        "token_endpoint": format!("{}/token", seen.base),
        "code_challenge_methods_supported": ["S256"],
        "dpop_signing_alg_values_supported": ["RS256", "ES256"],
    });
    let app = Router::new()
        .route(
            "/.well-known/oauth-protected-resource/mcp",
            get(move |State(seen): State<Arc<Seen>>| async move {
                if seen.broken.load(Ordering::SeqCst) {
                    StatusCode::NOT_FOUND.into_response()
                } else {
                    Json(resource).into_response()
                }
            }),
        )
        .route(
            "/.well-known/oauth-authorization-server",
            get(move || async move { Json(server) }),
        )
        .route(
            "/.well-known/oauth-protected-resource",
            get(|State(seen): State<Arc<Seen>>| async move {
                if seen.neighbor {
                    Json(json!({
                        "resource": format!("{}/other", seen.base),
                        "dpop_signing_alg_values_supported": ["ES256"],
                    }))
                    .into_response()
                } else {
                    StatusCode::NOT_FOUND.into_response()
                }
            }),
        )
        .route("/token", post(token))
        // Like many servers, this one takes only POST.
        .route("/mcp", post(mcp))
        .route("/old", any(|| async { Redirect::temporary("/mcp") }))
        .with_state(Arc::clone(&seen));
    tokio::spawn(async move { axum::serve(listener, app).await });

    let directory = tempfile::tempdir().unwrap();
    let db = SqliteStore::open(directory.path().join("auth.db"))
        .await
        .unwrap();
    let config = serde_json::from_value(json!({
        "name": "bound",
        "url": format!("{}/mcp", seen.base),
        "oauth": {
            "mode": "authorization_code_pkce",
            "registration": {"strategy": "preregistered", "client_id": "client"},
            "scopes": ["read"],
        },
    }))
    .unwrap();
    let manager = UpstreamOauthManager::new(
        db.clone(),
        encryption(),
        config,
        "http://127.0.0.1/callback".into(),
    );
    Fixture {
        _directory: directory,
        db,
        seen,
        manager,
    }
}

fn encryption() -> EncryptionKey {
    load_key("AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=").unwrap()
}

impl Fixture {
    /// Sign in as `subject`; gives the authorization address that was used.
    async fn sign_in(&self, subject: &str) -> Url {
        let begun = self.manager.begin_authorization(subject).await.unwrap();
        let url = Url::parse(&begun.authorization_url).unwrap();
        let state = query(&url, "state").unwrap();
        self.manager
            .complete_authorization_callback(subject, "code", &state)
            .await
            .unwrap();
        url
    }

    async fn call(&self, path: &str, token: &str) -> (StatusCode, String) {
        let client = reqwest::Client::new();
        let request = client
            .post(format!("{}{path}?q=1", self.seen.base))
            .body("{}");
        let response = send(request, token).await.unwrap();
        (response.status(), response.text().await.unwrap())
    }

    fn proofs(&self) -> usize {
        self.seen.token_proofs.load(Ordering::SeqCst)
    }
}

fn query(url: &Url, name: &str) -> Option<String> {
    url.query_pairs()
        .find(|(key, _)| key == name)
        .map(|(_, value)| value.into_owned())
}

#[tokio::test]
async fn sign_in_renewal_and_calls_all_use_one_key() {
    let switch = Switched::to(true).await;
    let fixture = fixture(Seen {
        wants_nonce: true,
        ..Seen::default()
    })
    .await;
    let url = fixture.sign_in("alice").await;
    let key = key_for(&encryption(), "bound", "alice").unwrap();
    assert_eq!(query(&url, "dpop_jkt"), Some(key.thumbprint()));
    assert_eq!(
        fixture.seen.binds.lock().unwrap().as_deref(),
        Some(key.thumbprint().as_str())
    );
    // The first try learned the nonce, the second used it.
    assert_eq!(fixture.seen.token_requests.load(Ordering::SeqCst), 2);

    let token = fixture
        .manager
        .access_token_for_subject("alice")
        .await
        .unwrap();
    assert_eq!(
        fixture.call("/mcp", &token).await,
        (StatusCode::OK, "DPoP".into())
    );
    assert_eq!(fixture.seen.mcp_requests.load(Ordering::SeqCst), 2);
    assert_eq!(fixture.call("/mcp", &token).await.0, StatusCode::OK);
    assert_eq!(
        fixture.seen.mcp_requests.load(Ordering::SeqCst),
        3,
        "a known nonce needs no second try"
    );

    // Turned off, a bound grant still renews and works with its key.
    let _on = set(false);
    assert!(
        fixture
            .manager
            .refresh_rejected_auth_client("alice", &token)
            .await
            .unwrap()
    );
    assert_eq!(fixture.proofs(), 2);
    let renewed = fixture
        .manager
        .access_token_for_subject("alice")
        .await
        .unwrap();
    assert_ne!(renewed, token);
    assert_eq!(
        fixture.call("/mcp", &renewed).await,
        (StatusCode::OK, "DPoP".into())
    );
    drop(switch);
}

#[tokio::test]
async fn without_the_setting_or_support_everything_stays_bearer() {
    for (on, resource_silent, bearer_only_answer) in [
        (false, false, false),
        (true, true, false),
        (true, false, true),
    ] {
        let _switch = Switched::to(on).await;
        let fixture = fixture(Seen {
            resource_silent,
            bearer_only_answer,
            ..Seen::default()
        })
        .await;
        let url = fixture.sign_in("alice").await;
        assert_eq!(
            query(&url, "dpop_jkt").is_some(),
            on && !resource_silent,
            "{on} {resource_silent}"
        );
        assert_eq!(fixture.proofs(), usize::from(bearer_only_answer));
        let token = fixture
            .manager
            .access_token_for_subject("alice")
            .await
            .unwrap();
        assert_eq!(
            fixture.call("/mcp", &token).await,
            (StatusCode::OK, "Bearer".into())
        );
        assert!(
            fixture
                .manager
                .refresh_rejected_auth_client("alice", &token)
                .await
                .unwrap()
        );
        assert_eq!(fixture.proofs(), usize::from(bearer_only_answer));
    }
}

#[tokio::test]
async fn a_server_may_say_it_takes_dpop_only_in_its_challenge() {
    let _switch = Switched::to(true).await;
    let fixture = fixture(Seen {
        resource_silent: true,
        challenges: true,
        ..Seen::default()
    })
    .await;
    let url = fixture.sign_in("alice").await;
    assert!(query(&url, "dpop_jkt").is_some());
    assert_eq!(fixture.proofs(), 1);
}

#[tokio::test]
async fn another_server_on_the_host_does_not_speak_for_this_one() {
    let _switch = Switched::to(true).await;
    // With its own document silent, and with none at all.
    for broken in [false, true] {
        let fixture = fixture(Seen {
            resource_silent: true,
            neighbor: true,
            broken: broken.into(),
            ..Seen::default()
        })
        .await;
        let begun = fixture.manager.begin_authorization("alice").await.unwrap();
        assert!(!begun.authorization_url.contains("dpop_jkt"), "{broken}");
    }
}

#[tokio::test]
async fn a_failed_lookup_changes_no_sign_in() {
    let switch = Switched::to(true).await;
    let fixture = fixture(Seen::default()).await;
    let begun = fixture.manager.begin_authorization("alice").await.unwrap();
    let url = Url::parse(&begun.authorization_url).unwrap();

    // Meanwhile the lookup fails for someone else, and the setting goes off.
    fixture.seen.broken.store(true, Ordering::SeqCst);
    let other = fixture.manager.begin_authorization("bob").await.unwrap();
    assert!(!other.authorization_url.contains("dpop_jkt"));
    let _off = set(false);
    fixture
        .manager
        .complete_authorization_callback("alice", "code", &query(&url, "state").unwrap())
        .await
        .unwrap();
    assert_eq!(fixture.proofs(), 1);

    // The next sign-in keeps the kind of the last one. A server that is too
    // busy to answer the last question counts as a failed lookup too.
    let _on = set(true);
    let again = fixture.sign_in("alice").await;
    assert!(query(&again, "dpop_jkt").is_some());
    assert_eq!(fixture.proofs(), 2);
    drop(switch);
}

#[tokio::test]
async fn the_stock_client_gets_a_proof_in_place_of_the_bearer() {
    let _switch = Switched::to(true).await;
    let fixture = fixture(Seen::default()).await;
    fixture.sign_in("alice").await;
    let token = fixture
        .manager
        .access_token_for_subject("alice")
        .await
        .unwrap();
    let address = format!("{}/mcp", fixture.seen.base);
    for method in ["POST", "GET", "DELETE"] {
        let mut headers = HashMap::new();
        let bearer =
            ProofHttpClient::prove(Some(token.clone()), method, &address, &mut headers).unwrap();
        assert_eq!(bearer, None);
        assert_eq!(headers[&AUTHORIZATION], format!("DPoP {token}").as_str());
        let proof = verify_proof(
            headers[&PROOF_HEADER].to_str().unwrap(),
            ProofTarget {
                method,
                uris: std::slice::from_ref(&address),
                access_token: Some(&token),
            },
        );
        assert!(proof.is_ok(), "{method}");
    }
    let mut headers = HashMap::new();
    let plain = ProofHttpClient::prove(Some("plain".into()), "POST", &address, &mut headers);
    assert_eq!(plain.unwrap().as_deref(), Some("plain"));
    assert!(headers.is_empty());
}

#[tokio::test]
async fn a_redirect_gets_a_proof_for_its_own_address() {
    let _switch = Switched::to(true).await;
    let fixture = fixture(Seen {
        wants_nonce: true,
        ..Seen::default()
    })
    .await;
    fixture.sign_in("alice").await;
    let token = fixture
        .manager
        .access_token_for_subject("alice")
        .await
        .unwrap();
    assert_eq!(
        fixture.call("/old", &token).await,
        (StatusCode::OK, "DPoP".into())
    );
}

#[tokio::test]
async fn a_refused_token_is_sent_once_and_never_as_a_bearer() {
    let _switch = Switched::to(true).await;
    let fixture = fixture(Seen::default()).await;
    fixture.sign_in("alice").await;
    let token = fixture
        .manager
        .access_token_for_subject("alice")
        .await
        .unwrap();
    fixture.seen.refuse.store(true, Ordering::SeqCst);
    assert_eq!(
        fixture.call("/mcp", &token).await.0,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(fixture.seen.mcp_requests.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn a_restart_finds_the_binding_in_the_stored_credential() {
    let _switch = Switched::to(true).await;
    let fixture = fixture(Seen::default()).await;
    fixture.sign_in("alice").await;
    let token = fixture
        .manager
        .access_token_for_subject("alice")
        .await
        .unwrap();
    BOUND
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .keys
        .remove(&token_id(&token));
    assert!(bound_key(&token).is_none());
    SqliteCredentialStore::new(fixture.db.clone(), encryption(), "bound", "alice")
        .load()
        .await
        .unwrap()
        .unwrap();
    assert!(bound_key(&token).is_some());
}

#[test]
fn keys_differ_by_upstream_and_subject_and_keep_their_boundaries() {
    let thumbprint = |upstream: &str, subject: &str| {
        key_for(&encryption(), upstream, subject)
            .unwrap()
            .thumbprint()
    };
    let one = thumbprint("ab", "c");
    assert_eq!(one, thumbprint("ab", "c"));
    assert_ne!(one, thumbprint("a", "bc"));
    assert_ne!(one, thumbprint("ab", "d"));
    let other = load_key("AQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQE=").unwrap();
    assert_ne!(one, key_for(&other, "ab", "c").unwrap().thumbprint());
}

#[test]
fn a_websocket_handshake_is_proved_as_its_http_request() {
    let response: OAuthTokenResponse = serde_json::from_value(json!({
        "access_token": "websocket-token", "token_type": "DPoP",
    }))
    .unwrap();
    remember(&encryption(), "peer", "alice", &response);
    let url = Url::parse("wss://labby.example/v1/agent-host?x=1").unwrap();
    let headers = credential_headers("websocket-token", "GET", &url).unwrap();
    assert_eq!(headers[AUTHORIZATION], "DPoP websocket-token");
    verify_proof(
        headers[PROOF_HEADER].to_str().unwrap(),
        ProofTarget {
            method: "GET",
            uris: &["https://labby.example/v1/agent-host".into()],
            access_token: Some("websocket-token"),
        },
    )
    .unwrap();
    let bearer = credential_headers("another-token", "GET", &url).unwrap();
    assert_eq!(bearer[AUTHORIZATION], "Bearer another-token");
    assert!(!bearer.contains_key(PROOF_HEADER));
}

#[test]
fn only_one_valid_nonce_is_kept() {
    let key = key_for(&encryption(), "nonces", "alice").unwrap();
    let url = Url::parse("https://nonce.example/mcp").unwrap();
    let source = NonceSource::Resource;
    for bad in [&["a b"][..], &["a\"b"], &["", ""], &["one", "two"]] {
        let mut headers = HeaderMap::new();
        for value in bad {
            headers.append(NONCE_HEADER, HeaderValue::from_str(value).unwrap());
        }
        assert_eq!(remember_nonce(&key, &url, source, &headers), None);
    }
    let mut headers = HeaderMap::new();
    headers.insert(NONCE_HEADER, HeaderValue::from_static("good~nonce"));
    assert!(remember_nonce(&key, &url, source, &headers).is_some());
    assert_eq!(nonce(&key, &url, source).as_deref(), Some("good~nonce"));
    assert_eq!(nonce(&key, &url, NonceSource::TokenEndpoint), None);
}

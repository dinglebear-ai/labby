use super::*;
use std::sync::{Arc, Mutex};

use crate::callback_relay::target::resolve_explicit_target;
use axum::{
    Router,
    body::Bytes,
    extract::State,
    http::{HeaderMap, HeaderValue, Method, StatusCode, header},
    response::IntoResponse,
    routing::any,
};
use tokio::task::JoinHandle;
use tokio::time::sleep;

#[derive(Debug, Clone, PartialEq, Eq)]
struct SeenRequest {
    method: String,
    path_and_query: String,
    body: Vec<u8>,
    headers: Vec<(String, String)>,
}

#[derive(Clone)]
struct UpstreamState {
    seen_requests: Arc<Mutex<Vec<SeenRequest>>>,
    response_status: StatusCode,
    response_body: &'static str,
    response_headers: Vec<(&'static str, &'static str)>,
    delay: Duration,
}

#[tokio::test(flavor = "current_thread")]
async fn oauth_local_relay_forwards_callback_requests_end_to_end() {
    let seen_requests = Arc::new(Mutex::new(Vec::new()));
    let upstream = spawn_upstream(UpstreamState {
        seen_requests: seen_requests.clone(),
        response_status: StatusCode::CREATED,
        response_body: "ok-from-upstream",
        response_headers: vec![
            (header::CONTENT_TYPE.as_str(), "text/plain; charset=utf-8"),
            (header::CONNECTION.as_str(), "close"),
            (header::SET_COOKIE.as_str(), "oauth=secret; HttpOnly"),
        ],
        delay: Duration::from_millis(0),
    })
    .await;

    let relay_addr = available_loopback_addr().await;
    let relay = spawn_relay(LocalRelayConfig {
        bind_addr: relay_addr,
        resolved_target: resolve_explicit_target(
            &format!("http://{}/callback/node-a", upstream.addr),
            Some(relay_addr.port()),
        )
        .unwrap(),
        request_timeout: Duration::from_millis(250),
    })
    .await;

    // See api/state.rs::build_protected_mcp_http_client for why this
    // call is needed under "rustls-no-provider" -- idempotent, safe
    // to ignore Err.
    drop(rustls::crypto::ring::default_provider().install_default());
    let response = reqwest::Client::new()
        .post(format!(
            "http://{}/callback/node-a/extra?code=abc&state=xyz",
            relay_addr
        ))
        .header(
            header::CONTENT_TYPE.as_str(),
            "application/x-www-form-urlencoded",
        )
        .header(header::AUTHORIZATION.as_str(), "Bearer secret-token")
        .header(header::COOKIE.as_str(), "lab_session=secret")
        .body("grant_type=authorization_code")
        .send()
        .await
        .expect("relay request should succeed");

    let response_headers = response.headers().clone();
    let response_status = response.status();
    let response_body = response.text().await.expect("body should decode");

    let seen = seen_requests.lock().unwrap().clone();
    assert_eq!(seen.len(), 1);
    assert_eq!(seen[0].method, "POST");
    assert_eq!(
        seen[0].path_and_query,
        "/callback/node-a/extra?code=abc&state=xyz"
    );
    assert_eq!(seen[0].body, b"grant_type=authorization_code");
    assert_eq!(response_status, StatusCode::CREATED);
    assert_eq!(response_body, "ok-from-upstream");
    assert_eq!(
        response_headers[header::CONTENT_TYPE],
        HeaderValue::from_static("text/plain; charset=utf-8")
    );
    assert!(response_headers.get(header::CONNECTION).is_none());
    assert!(response_headers.get(header::SET_COOKIE).is_none());
    assert!(
        seen[0]
            .headers
            .iter()
            .all(|(name, _)| name != header::AUTHORIZATION.as_str())
    );
    assert!(
        seen[0]
            .headers
            .iter()
            .all(|(name, _)| name != header::COOKIE.as_str())
    );

    relay.abort();
    upstream.handle.abort();
}

#[tokio::test(flavor = "current_thread")]
async fn oauth_local_relay_rejects_paths_outside_the_target_boundary() {
    let upstream = spawn_upstream(UpstreamState {
        seen_requests: Arc::new(Mutex::new(Vec::new())),
        response_status: StatusCode::OK,
        response_body: "ok",
        response_headers: vec![(header::CONTENT_TYPE.as_str(), "text/plain")],
        delay: Duration::from_millis(0),
    })
    .await;

    let relay_addr = available_loopback_addr().await;
    let relay = spawn_relay(LocalRelayConfig {
        bind_addr: relay_addr,
        resolved_target: resolve_explicit_target(
            &format!("http://{}/callback", upstream.addr),
            Some(relay_addr.port()),
        )
        .unwrap(),
        request_timeout: Duration::from_millis(250),
    })
    .await;

    // See api/state.rs::build_protected_mcp_http_client for why this
    // call is needed under "rustls-no-provider" -- idempotent, safe
    // to ignore Err.
    drop(rustls::crypto::ring::default_provider().install_default());
    let response = reqwest::Client::new()
        .get(format!("http://{}/callback2/extra?code=abc", relay_addr))
        .send()
        .await
        .expect("relay request should succeed");
    let status = response.status();
    let body = response.text().await.expect("body should decode");

    assert_eq!(status, StatusCode::NOT_FOUND);
    assert!(body.contains("path not under relay target"));

    relay.abort();
    upstream.handle.abort();
}

#[tokio::test(flavor = "current_thread")]
async fn oauth_local_relay_forwards_upstream_redirect_location() {
    // The local relay only forwards to an operator-configured trusted
    // target, so it should preserve `Location` on 3xx responses (unlike
    // the public relay, which strips it to prevent open redirects on a
    // trust boundary open to the internet). See header_filter.rs for the
    // policy rationale.
    let upstream = spawn_upstream(UpstreamState {
        seen_requests: Arc::new(Mutex::new(Vec::new())),
        response_status: StatusCode::FOUND,
        response_body: "",
        response_headers: vec![(
            header::LOCATION.as_str(),
            "https://example.com/oauth/success",
        )],
        delay: Duration::from_millis(0),
    })
    .await;

    let relay_addr = available_loopback_addr().await;
    let relay = spawn_relay(LocalRelayConfig {
        bind_addr: relay_addr,
        resolved_target: resolve_explicit_target(
            &format!("http://{}/callback/node-a", upstream.addr),
            Some(relay_addr.port()),
        )
        .unwrap(),
        request_timeout: Duration::from_millis(250),
    })
    .await;

    // See api/state.rs::build_protected_mcp_http_client for why this
    // call is needed under "rustls-no-provider" -- idempotent, safe
    // to ignore Err.
    drop(rustls::crypto::ring::default_provider().install_default());
    let response = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap()
        .get(format!(
            "http://{}/callback/node-a?code=abc&state=xyz",
            relay_addr
        ))
        .send()
        .await
        .expect("relay request should succeed");

    assert_eq!(response.status(), StatusCode::FOUND);
    assert_eq!(
        response
            .headers()
            .get(header::LOCATION)
            .map(|v| v.to_str().unwrap()),
        Some("https://example.com/oauth/success")
    );

    relay.abort();
    upstream.handle.abort();
}

#[tokio::test(flavor = "current_thread")]
async fn oauth_local_relay_returns_bad_gateway_for_unreachable_target() {
    let upstream_addr = available_loopback_addr().await;
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let relay_addr = listener.local_addr().unwrap();
    let relay_config = LocalRelayConfig {
        bind_addr: relay_addr,
        resolved_target: resolve_explicit_target(
            &format!("http://{}/callback/node-a", upstream_addr),
            Some(relay_addr.port()),
        )
        .unwrap(),
        request_timeout: Duration::from_millis(100),
    };
    let relay = tokio::spawn(async move {
        serve_local_relay(listener, relay_config).await.unwrap();
    });
    sleep(Duration::from_millis(25)).await;

    // See api/state.rs::build_protected_mcp_http_client for why this
    // call is needed under "rustls-no-provider" -- idempotent, safe
    // to ignore Err.
    drop(rustls::crypto::ring::default_provider().install_default());
    let response = reqwest::Client::new()
        .get(format!("http://{}/callback/node-a?code=abc", relay_addr))
        .send()
        .await
        .expect("relay should return a response");
    let status = response.status();
    let body = response.text().await.expect("body should decode");

    // On Linux the OS returns ECONNREFUSED immediately → 502 BAD_GATEWAY.
    // On Windows a loopback connection to a closed port may time out instead
    // of getting ECONNREFUSED → 504 GATEWAY_TIMEOUT. Both are correct here.
    assert!(
        status == StatusCode::BAD_GATEWAY || status == StatusCode::GATEWAY_TIMEOUT,
        "expected 502 or 504, got {status}"
    );
    assert!(!body.contains("code=abc"));

    relay.abort();
}

#[tokio::test(flavor = "current_thread")]
async fn oauth_local_relay_returns_gateway_timeout_for_slow_target() {
    let upstream = spawn_upstream(UpstreamState {
        seen_requests: Arc::new(Mutex::new(Vec::new())),
        response_status: StatusCode::OK,
        response_body: "slow",
        response_headers: vec![(header::CONTENT_TYPE.as_str(), "text/plain")],
        delay: Duration::from_millis(150),
    })
    .await;

    let relay_addr = available_loopback_addr().await;
    let relay = spawn_relay(LocalRelayConfig {
        bind_addr: relay_addr,
        resolved_target: resolve_explicit_target(
            &format!("http://{}/callback/node-a", upstream.addr),
            Some(relay_addr.port()),
        )
        .unwrap(),
        request_timeout: Duration::from_millis(25),
    })
    .await;

    // See api/state.rs::build_protected_mcp_http_client for why this
    // call is needed under "rustls-no-provider" -- idempotent, safe
    // to ignore Err.
    drop(rustls::crypto::ring::default_provider().install_default());
    let response = reqwest::Client::new()
        .get(format!("http://{}/callback/node-a?code=abc", relay_addr))
        .send()
        .await
        .expect("relay should return a response");
    let status = response.status();
    let body = response.text().await.expect("body should decode");

    assert_eq!(status, StatusCode::GATEWAY_TIMEOUT);
    assert!(body.contains("timed out"));

    relay.abort();
    upstream.handle.abort();
}

#[tokio::test(flavor = "current_thread")]
async fn oauth_local_relay_returns_bind_error_on_port_collision() {
    let occupied = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let bind_addr = occupied.local_addr().unwrap();

    let result = run_local_relay(LocalRelayConfig {
        bind_addr,
        resolved_target: resolve_explicit_target(
            "http://127.0.0.1:48081/callback/node-a",
            Some(bind_addr.port()),
        )
        .unwrap(),
        request_timeout: Duration::from_millis(100),
    })
    .await;

    assert!(matches!(result, Err(OauthRelayError::Bind { .. })));
}

#[tokio::test(flavor = "current_thread")]
async fn oauth_local_relay_rejects_oversized_callback_query_before_forwarding() {
    let relay_addr = available_loopback_addr().await;
    let relay = spawn_relay(LocalRelayConfig {
        bind_addr: relay_addr,
        resolved_target: resolve_explicit_target(
            "http://127.0.0.1:9/callback/node-a",
            Some(relay_addr.port()),
        )
        .unwrap(),
        request_timeout: Duration::from_millis(100),
    })
    .await;

    let response = reqwest::Client::new()
        .get(format!(
            "http://{relay_addr}/callback/node-a?code={}",
            "x".repeat(MAX_CALLBACK_QUERY_BYTES + 1)
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::URI_TOO_LONG);
    let body = response.text().await.unwrap();
    assert!(!body.contains(&"x".repeat(128)));

    relay.abort();
}

#[test]
fn response_body_transport_error_redacts_callback_credentials() {
    drop(rustls::crypto::ring::default_provider().install_default());
    let url = reqwest::Url::parse(
        "http://127.0.0.1:8765/callback/node?code=private-code&state=private-state",
    )
    .unwrap();
    let transport_error = reqwest::Client::new()
        .get("http://[invalid")
        .build()
        .unwrap_err()
        .with_url(url.clone());
    assert!(transport_error.to_string().contains("private-code"));
    let error = labby_runtime::response_body::CappedResponseBodyError::Transport(transport_error);
    let rendered = format_response_body_error(&url, &error);
    assert!(rendered.contains("127.0.0.1:8765/callback/node"));
    assert!(!rendered.contains("private-code"));
    assert!(!rendered.contains("private-state"));
}

#[test]
fn redact_forward_target_strips_query_and_fragment() {
    // The relay logs `%redact_forward_target(...)` for the target field.
    // Verify the function strips query params and fragment so secrets
    // in OAuth callback URLs never appear in structured logs.
    let url =
        reqwest::Url::parse("http://127.0.0.1:38935/callback/node-a?token=secret-value#fragment")
            .unwrap();
    let redacted = redact_forward_target(&url);
    assert!(
        !redacted.contains("token=secret-value"),
        "query param leaked: {redacted}"
    );
    assert!(
        !redacted.contains("fragment"),
        "fragment leaked: {redacted}"
    );
    assert!(redacted.contains("127.0.0.1"), "host missing: {redacted}");
    assert!(
        redacted.contains("/callback/node-a"),
        "path missing: {redacted}"
    );
}

#[test]
fn redact_forward_target_strips_userinfo() {
    let url =
        reqwest::Url::parse("http://operator:super-secret@127.0.0.1:38935/callback?code=secret")
            .unwrap();
    let redacted = redact_forward_target(&url);
    assert!(!redacted.contains("operator"));
    assert!(!redacted.contains("super-secret"));
    assert!(!redacted.contains("code=secret"));
}

#[test]
fn suffix_path_for_request_requires_segment_boundary() {
    assert_eq!(
        suffix_path_for_request("/callback", "/callback2/extra"),
        Err("path not under relay target")
    );
    assert_eq!(
        suffix_path_for_request("/callback/node-a", "/callback/node-a/extra"),
        Ok("extra".to_string())
    );
    assert_eq!(
        suffix_path_for_request("/callback", "/callback"),
        Ok(String::new())
    );
}

async fn spawn_upstream(state: UpstreamState) -> UpstreamHandle {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let app = Router::new()
        .fallback(any(upstream_handler))
        .with_state(state);
    let handle = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    UpstreamHandle { addr, handle }
}

async fn upstream_handler(
    State(state): State<UpstreamState>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> impl IntoResponse {
    state.seen_requests.lock().unwrap().push(SeenRequest {
        method: method.to_string(),
        path_and_query: uri
            .path_and_query()
            .map_or_else(|| uri.path().to_string(), ToString::to_string),
        body: body.to_vec(),
        headers: headers
            .iter()
            .filter_map(|(name, value)| {
                value
                    .to_str()
                    .ok()
                    .map(|value| (name.as_str().to_string(), value.to_string()))
            })
            .collect(),
    });

    if !state.delay.is_zero() {
        sleep(state.delay).await;
    }

    let mut headers = HeaderMap::new();
    for (name, value) in &state.response_headers {
        headers.insert(*name, HeaderValue::from_str(value).unwrap());
    }
    (state.response_status, headers, state.response_body)
}

async fn available_loopback_addr() -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    drop(listener);
    addr
}

async fn spawn_relay(config: LocalRelayConfig) -> JoinHandle<()> {
    let handle = tokio::spawn(async move {
        run_local_relay(config).await.unwrap();
    });
    sleep(Duration::from_millis(25)).await;
    handle
}

struct UpstreamHandle {
    addr: SocketAddr,
    handle: JoinHandle<()>,
}

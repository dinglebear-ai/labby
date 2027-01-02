use super::*;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};

use axum::{
    Router,
    body::Bytes,
    extract::State,
    http::{HeaderValue, Uri, header},
    response::IntoResponse,
    routing::any,
};
use tokio::net::TcpListener;
use tokio::task::JoinHandle;

use crate::callback_relay::public_relay::{MachineId, PUBLIC_RESPONSE_LIMIT_BYTES};

#[derive(Clone)]
struct UpstreamState {
    seen_headers: Arc<Mutex<HeaderMap>>,
    seen_method: Arc<Mutex<Option<Method>>>,
    seen_uri: Arc<Mutex<Option<Uri>>>,
    seen_body: Arc<Mutex<Bytes>>,
    status: StatusCode,
    headers: HeaderMap,
    body: Bytes,
}

#[tokio::test]
async fn public_forwarder_does_not_follow_redirects() {
    let mut headers = HeaderMap::new();
    headers.insert(
        header::LOCATION,
        HeaderValue::from_static("https://example.com"),
    );
    let upstream =
        spawn_upstream(StatusCode::FOUND, headers, Bytes::from_static(b"redirect")).await;
    let response = forward_to(&upstream, HeaderMap::new(), Bytes::new())
        .await
        .unwrap();

    assert_eq!(response.status, StatusCode::FOUND);
    upstream.handle.abort();
}

#[tokio::test]
async fn public_forwarder_preserves_suffix_query_and_body() {
    let upstream =
        spawn_upstream(StatusCode::OK, HeaderMap::new(), Bytes::from_static(b"ok")).await;

    forward_to_with_parts(
        &upstream,
        "extra/path".into(),
        Some("code=abc&state=xyz&iss=https%3A%2F%2Fdinglebear.ai".into()),
        HeaderMap::new(),
        Bytes::from_static(b"callback-body"),
    )
    .await
    .unwrap();

    assert_eq!(*upstream.seen_method.lock().unwrap(), Some(Method::POST));
    assert_eq!(
        upstream
            .seen_uri
            .lock()
            .unwrap()
            .as_ref()
            .unwrap()
            .to_string(),
        "/callback/devhost/extra/path?code=abc&state=xyz&iss=https%3A%2F%2Fdinglebear.ai"
    );
    assert_eq!(
        upstream.seen_body.lock().unwrap().as_ref(),
        b"callback-body"
    );
    upstream.handle.abort();
}

#[test]
fn oauth_callback_query_presence_detects_names_without_exposing_values() {
    assert_eq!(
        oauth_callback_query_presence(Some(
            "code=secret-code&state=secret-state&iss=https%3A%2F%2Fdinglebear.ai"
        )),
        OAuthCallbackQueryPresence {
            has_code: true,
            has_state: true,
            has_issuer: true,
        }
    );
    assert_eq!(
        oauth_callback_query_presence(Some("error=access_denied")),
        OAuthCallbackQueryPresence::default()
    );
}

#[tokio::test]
async fn public_forwarder_strips_location_and_set_cookie() {
    let mut headers = HeaderMap::new();
    headers.insert(
        header::LOCATION,
        HeaderValue::from_static("https://example.com"),
    );
    headers.insert(header::SET_COOKIE, HeaderValue::from_static("secret=1"));
    headers.insert(header::CONTENT_TYPE, HeaderValue::from_static("text/plain"));
    let upstream = spawn_upstream(StatusCode::OK, headers, Bytes::from_static(b"ok")).await;
    let response = forward_to(&upstream, HeaderMap::new(), Bytes::new())
        .await
        .unwrap();

    assert!(response.headers.get(header::LOCATION).is_none());
    assert!(response.headers.get(header::SET_COOKIE).is_none());
    assert!(response.headers.get(header::CONTENT_TYPE).is_some());
    upstream.handle.abort();
}

#[tokio::test]
async fn public_forwarder_rejects_large_response() {
    let upstream = spawn_upstream(
        StatusCode::OK,
        HeaderMap::new(),
        Bytes::from(vec![b'a'; PUBLIC_RESPONSE_LIMIT_BYTES + 1]),
    )
    .await;

    let error = forward_to(&upstream, HeaderMap::new(), Bytes::new())
        .await
        .expect_err("large response should fail");

    assert!(matches!(error, PublicRelayError::ResponseTooLarge));
    upstream.handle.abort();
}

#[tokio::test]
async fn public_forwarder_drops_auth_and_cookie_request_headers() {
    let upstream =
        spawn_upstream(StatusCode::OK, HeaderMap::new(), Bytes::from_static(b"ok")).await;
    let mut headers = HeaderMap::new();
    headers.insert(
        header::AUTHORIZATION,
        HeaderValue::from_static("Bearer secret"),
    );
    headers.insert(
        header::COOKIE,
        HeaderValue::from_static("lab_session=secret"),
    );
    headers.insert(header::CONTENT_TYPE, HeaderValue::from_static("text/plain"));

    forward_to(&upstream, headers, Bytes::new()).await.unwrap();

    let seen = upstream.seen_headers.lock().unwrap().clone();
    assert!(seen.get(header::AUTHORIZATION).is_none());
    assert!(seen.get(header::COOKIE).is_none());
    assert!(seen.get(header::CONTENT_TYPE).is_some());
    upstream.handle.abort();
}

#[tokio::test]
async fn public_forwarder_rejects_normalized_suffix_escape() {
    let upstream =
        spawn_upstream(StatusCode::OK, HeaderMap::new(), Bytes::from_static(b"ok")).await;
    let forwarder = PublicRelayForwarder::new().unwrap();
    let machine = MachineId::parse("devhost").unwrap();
    let mut url = url::Url::parse("http://100.99.0.1:38935/callback/devhost").unwrap();
    url.set_host(Some(&upstream.addr.ip().to_string())).unwrap();
    url.set_port(Some(upstream.addr.port())).unwrap();
    let target = RelayTarget::from_validated_parts_for_tests(machine, url);

    let error = forwarder
        .forward(ForwardRequest {
            method: Method::GET,
            target,
            suffix_path: "%2e%2e/%2e%2e/secret".into(),
            query: None,
            headers: HeaderMap::new(),
            body: Bytes::new(),
        })
        .await
        .expect_err("normalized suffix should not escape callback base");

    assert!(matches!(error, PublicRelayError::InvalidSuffix(_)));
    upstream.handle.abort();
}

async fn forward_to(
    upstream: &UpstreamHandle,
    headers: HeaderMap,
    body: Bytes,
) -> Result<ForwardResponse, PublicRelayError> {
    forward_to_with_parts(upstream, String::new(), None, headers, body).await
}

async fn forward_to_with_parts(
    upstream: &UpstreamHandle,
    suffix_path: String,
    query: Option<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<ForwardResponse, PublicRelayError> {
    let forwarder = PublicRelayForwarder::new().unwrap();
    let machine = MachineId::parse("devhost").unwrap();
    let target =
        RelayTarget::parse(machine.clone(), "http://100.99.0.1:38935/callback/devhost").unwrap();
    let mut url = target.url().clone();
    url.set_host(Some(&upstream.addr.ip().to_string())).unwrap();
    url.set_port(Some(upstream.addr.port())).unwrap();
    let target = RelayTarget::from_validated_parts_for_tests(machine, url);
    forwarder
        .forward(ForwardRequest {
            method: Method::POST,
            target,
            suffix_path,
            query,
            headers,
            body,
        })
        .await
}

async fn spawn_upstream(status: StatusCode, headers: HeaderMap, body: Bytes) -> UpstreamHandle {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let seen_headers = Arc::new(Mutex::new(HeaderMap::new()));
    let seen_method = Arc::new(Mutex::new(None));
    let seen_uri = Arc::new(Mutex::new(None));
    let seen_body = Arc::new(Mutex::new(Bytes::new()));
    let state = UpstreamState {
        seen_headers: seen_headers.clone(),
        seen_method: seen_method.clone(),
        seen_uri: seen_uri.clone(),
        seen_body: seen_body.clone(),
        status,
        headers,
        body,
    };
    let app = Router::new()
        .fallback(any(upstream_handler))
        .with_state(state);
    let handle = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    UpstreamHandle {
        addr,
        handle,
        seen_headers,
        seen_method,
        seen_uri,
        seen_body,
    }
}

async fn upstream_handler(
    State(state): State<UpstreamState>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> impl IntoResponse {
    *state.seen_method.lock().unwrap() = Some(method);
    *state.seen_uri.lock().unwrap() = Some(uri);
    *state.seen_headers.lock().unwrap() = headers;
    *state.seen_body.lock().unwrap() = body;
    (state.status, state.headers, state.body)
}

struct UpstreamHandle {
    addr: SocketAddr,
    handle: JoinHandle<()>,
    seen_headers: Arc<Mutex<HeaderMap>>,
    seen_method: Arc<Mutex<Option<Method>>>,
    seen_uri: Arc<Mutex<Option<Uri>>>,
    seen_body: Arc<Mutex<Bytes>>,
}

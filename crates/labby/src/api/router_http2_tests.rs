//! Requests over cleartext HTTP/2 name their host in `:authority` and send no
//! `Host` header.

use std::net::SocketAddr;
use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use http_body_util::BodyExt as _;
use hyper::client::conn::http2::SendRequest;
use hyper_util::rt::{TokioExecutor, TokioIo};

use super::tests::{protected_route_config, test_lab_auth_state};
use super::*;

async fn connect(tempdir: &tempfile::TempDir) -> SendRequest<Body> {
    let manager = Arc::new(
        crate::dispatch::gateway::config_store::test_gateway_manager(
            tempdir.path().join("gateway.toml"),
            crate::dispatch::gateway::manager::GatewayRuntimeHandle::default(),
        ),
    );
    let config = protected_route_config(
        "telemetry",
        "mcp.example.com",
        "/telemetry",
        "http://10.0.0.2:3100",
    );
    manager
        .seed_config_unchecked_for_tests(config.to_gateway_config())
        .await;
    let app = build_router(
        AppState::new()
            .with_config(config)
            .with_gateway_manager(manager),
        Some("static-token".to_string()),
        Some(test_lab_auth_state().await),
        None,
        &[],
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(
            listener,
            app.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .await
        .unwrap();
    });
    let stream = tokio::net::TcpStream::connect(address).await.unwrap();
    let (sender, connection) =
        hyper::client::conn::http2::handshake(TokioExecutor::new(), TokioIo::new(stream))
            .await
            .unwrap();
    tokio::spawn(connection);
    sender
}

async fn send(sender: &mut SendRequest<Body>, request: Request<Body>) -> (StatusCode, Vec<u8>) {
    let response = sender.send_request(request).await.unwrap();
    assert_eq!(response.version(), axum::http::Version::HTTP_2);
    let status = response.status();
    let body = response.into_body().collect().await.unwrap().to_bytes();
    (status, body.to_vec())
}

#[tokio::test]
async fn http2_requests_reach_protected_routes_by_their_authority() {
    let tempdir = tempfile::tempdir().unwrap();
    let mut sender = connect(&tempdir).await;
    let get = |uri: &str| Request::builder().uri(uri).body(Body::empty()).unwrap();

    let (status, body) = send(
        &mut sender,
        get("http://mcp.example.com/.well-known/oauth-protected-resource/telemetry"),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let metadata: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(metadata["resource"], "https://mcp.example.com/telemetry");

    let (status, _) = send(&mut sender, get("http://mcp.example.com/telemetry")).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let (status, _) = send(&mut sender, get("http://other.example.com/telemetry")).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn http2_requests_pass_or_fail_host_validation_by_their_authority() {
    let tempdir = tempfile::tempdir().unwrap();
    let mut sender = connect(&tempdir).await;
    for service in ["setup", "doctor"] {
        for (authority, expected) in [
            ("127.0.0.1:8765", StatusCode::OK),
            ("localhost", StatusCode::OK),
            ("other.example.com", StatusCode::MISDIRECTED_REQUEST),
        ] {
            let request = Request::builder()
                .method("POST")
                .uri(format!("http://{authority}/v1/{service}"))
                .header(header::AUTHORIZATION, "Bearer static-token")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(r#"{"action":"help","params":{}}"#))
                .unwrap();
            let (status, body) = send(&mut sender, request).await;
            assert_eq!(
                status,
                expected,
                "{service} at {authority}: {}",
                String::from_utf8_lossy(&body)
            );
        }
    }
}

#[tokio::test]
async fn a_host_header_that_was_sent_is_kept() {
    for (uri, sent, expected) in [
        (
            "http://target.example.com/x",
            Some("sent.example.com"),
            Some("sent.example.com"),
        ),
        ("http://user@[::1]:8765/x", None, Some("[::1]:8765")),
        ("/x", None, None),
    ] {
        let mut request = Request::builder().uri(uri);
        if let Some(sent) = sent {
            request = request.header(header::HOST, sent);
        }
        let request = crate::api::host_validation::fill_host_from_authority(
            request.body(Body::empty()).unwrap(),
        )
        .await;
        let host = request.headers().get(header::HOST);
        assert_eq!(host.map(|host| host.to_str().unwrap()), expected, "{uri}");
    }
}

#[tokio::test]
async fn configured_hosts_require_bearer_or_oauth() {
    use tower::ServiceExt as _;

    let config: crate::config::LabConfig = toml::from_str(
        r#"
        [public_urls]
        app = "https://app.example.com"
        [auth]
        public_url = "https://login.example.com"
        [mcp]
        allowed_hosts = ["extra.example.com:443", "*"]
        "#,
    )
    .unwrap();
    for (token, oauth) in [
        (None, None),
        (Some("static-token".to_owned()), None),
        (None, Some(test_lab_auth_state().await)),
    ] {
        let authenticated = token.is_some() || oauth.is_some();
        let app = crate::cli::serve::build_http_router(
            AppState::new().with_config(config.clone()),
            token,
            oauth,
            &config.mcp,
            &[],
            Default::default(),
            false,
            false,
        )
        .unwrap();
        for host in [
            "app.example.com",
            "login.example.com",
            "extra.example.com",
            "foreign.example.com",
        ] {
            let request = Request::builder()
                .uri("/browser/socket")
                .header(header::HOST, host)
                .body(Body::empty())
                .unwrap();
            let status = app.clone().oneshot(request).await.unwrap().status();
            // An admitted host reaches the WebSocket extractor without an upgrade.
            let expected = if authenticated && host != "foreign.example.com" {
                StatusCode::BAD_REQUEST
            } else {
                StatusCode::MISDIRECTED_REQUEST
            };
            assert_eq!(status, expected, "{host}, authenticated={authenticated}");
        }
    }
}

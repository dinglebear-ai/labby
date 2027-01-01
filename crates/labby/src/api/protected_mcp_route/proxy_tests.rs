//! What a protected route answers itself when a request or its backend fails.

use std::sync::Arc;

use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use axum::response::Response;
use serde_json::Value;
use tower::ServiceExt as _;
use wiremock::matchers::{header as sent_header, method};
use wiremock::{Mock, MockServer, ResponseTemplate};

use crate::api::router::build_router;
use crate::api::router::tests::{
    issue_test_route_token, protected_named_upstream_config, test_lab_auth_state,
};
use crate::api::state::AppState;

/// A route at `/safe` in front of the upstream `restricted`, and a token for it.
async fn named_upstream_route(
    config: crate::config::LabConfig,
    tempdir: &tempfile::TempDir,
) -> (Router, String) {
    let manager = Arc::new(
        crate::dispatch::gateway::config_store::test_gateway_manager(
            tempdir.path().join("gateway.toml"),
            crate::dispatch::gateway::manager::GatewayRuntimeHandle::default(),
        ),
    );
    manager
        .seed_config_unchecked_for_tests(config.to_gateway_config())
        .await;
    let auth_state = test_lab_auth_state().await;
    let token = issue_test_route_token(&auth_state, "https://mcp.example.com/safe");
    let app = build_router(
        AppState::new()
            .with_config(config)
            .with_gateway_manager(manager),
        Some("static-token".into()),
        Some(auth_state),
        None,
        &[],
    );
    (app, token)
}

async fn post(app: &Router, token: &str, body: &str) -> Response {
    app.clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/safe")
                .header(header::HOST, "mcp.example.com")
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(body.to_owned()))
                .unwrap(),
        )
        .await
        .unwrap()
}

async fn json_body(response: Response) -> Value {
    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    serde_json::from_slice(&body).unwrap()
}

#[tokio::test]
async fn a_body_that_is_not_json_is_a_bad_request() {
    let backend = MockServer::start().await;
    let tempdir = tempfile::tempdir().unwrap();
    let (app, token) =
        named_upstream_route(protected_named_upstream_config(&backend.uri()), &tempdir).await;
    let response = post(&app, &token, r#"{"jsonrpc":"2.0","#).await;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    let body = json_body(response).await;
    assert_eq!(body["kind"], "bad_request");
    assert_eq!(body["origin"], "validation");
    assert_eq!(body["side_effects"], "none_expected");
    assert_eq!(body["recovery"]["action"], "revise_and_retry");
    assert!(backend.received_requests().await.unwrap().is_empty());
}

const PING: &str = r#"{"jsonrpc":"2.0","method":"ping","id":1}"#;

/// The route's answer to a backend that answers `template`.
async fn answer_to(template: ResponseTemplate) -> Response {
    let backend = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(template)
        .mount(&backend)
        .await;
    let tempdir = tempfile::tempdir().unwrap();
    let (app, token) =
        named_upstream_route(protected_named_upstream_config(&backend.uri()), &tempdir).await;
    post(&app, &token, PING).await
}

#[tokio::test]
async fn a_backend_that_refuses_labbys_credential_is_not_a_labby_sign_in_failure() {
    let response = answer_to(
        ResponseTemplate::new(401)
            .insert_header("www-authenticate", "Bearer realm=\"backend\"")
            .set_body_string("backend says no"),
    )
    .await;
    assert_eq!(response.status(), StatusCode::BAD_GATEWAY);
    assert!(!response.headers().contains_key(header::WWW_AUTHENTICATE));
    let body = json_body(response).await;
    assert_eq!(body["kind"], "bad_gateway");
    assert_eq!(body["side_effects"], "none_expected");
    assert_eq!(body["recovery"]["action"], "inspect_and_escalate");
    assert_eq!(body["recovery"]["same_arguments"], "never");
    let message = body["message"].as_str().unwrap();
    assert!(message.contains("`restricted` refused"), "{message}");
    assert!(message.contains("sign-in to Labby is fine"), "{message}");
}

#[tokio::test]
async fn an_upstream_account_that_is_not_connected_is_not_a_labby_sign_in_failure() {
    let backend = MockServer::start().await;
    let mut config = protected_named_upstream_config(&backend.uri());
    config.upstream[0].oauth = Some(
        serde_json::from_value(serde_json::json!({
            "mode": "authorization_code_pkce",
            "registration": {"strategy": "dynamic"},
        }))
        .unwrap(),
    );
    let tempdir = tempfile::tempdir().unwrap();
    let (app, token) = named_upstream_route(config, &tempdir).await;
    let response = post(&app, &token, PING).await;
    assert_eq!(response.status(), StatusCode::BAD_GATEWAY);
    assert_eq!(json_body(response).await["kind"], "oauth_needs_reauth");
    assert!(backend.received_requests().await.unwrap().is_empty());
}

#[tokio::test]
async fn a_backend_rate_limit_keeps_its_wait() {
    for (sent, milliseconds, advice) in [
        (Some("7"), Some(7000), "retry after 7 s"),
        (Some("Wed, 21 Oct 2026 07:28:00 GMT"), None, "retry later"),
        (None, None, "retry later"),
    ] {
        let mut template = ResponseTemplate::new(429);
        if let Some(sent) = sent {
            template = template.insert_header("retry-after", sent);
        }
        let response = answer_to(template).await;
        assert_eq!(response.status(), StatusCode::TOO_MANY_REQUESTS);
        assert_eq!(
            response
                .headers()
                .get(header::RETRY_AFTER)
                .map(|value| value.to_str().unwrap()),
            sent
        );
        let body = json_body(response).await;
        assert_eq!(body["kind"], "rate_limited");
        assert_eq!(
            body["recovery"]["retry_after_ms"].as_u64(),
            milliseconds,
            "{body}"
        );
        let message = body["message"].as_str().unwrap();
        assert!(message.contains("`restricted`"), "{message}");
        assert!(message.contains(advice), "{message}");
    }
}

#[tokio::test]
async fn other_backend_failures_pass_through_with_their_wait() {
    let response = answer_to(
        ResponseTemplate::new(503)
            .insert_header("retry-after", "30")
            .set_body_string("maintenance"),
    )
    .await;
    assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(response.headers()[header::RETRY_AFTER], "30");
    let body = axum::body::to_bytes(response.into_body(), 1024)
        .await
        .unwrap();
    assert_eq!(&body[..], b"maintenance");
}

const LIST_TOOLS: &str = r#"{"jsonrpc":"2.0","method":"tools/list","id":1}"#;

/// The route's answer to `tools/list` from a backend that answers `template`.
async fn tool_list_from(template: ResponseTemplate) -> Response {
    let backend = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(template)
        .mount(&backend)
        .await;
    let tempdir = tempfile::tempdir().unwrap();
    let (app, token) =
        named_upstream_route(protected_named_upstream_config(&backend.uri()), &tempdir).await;
    post(&app, &token, LIST_TOOLS).await
}

/// Servers built on rmcp open each stream with an event that has no data, and
/// may send notifications before the answer.
#[tokio::test]
async fn a_tool_list_arrives_after_other_events_of_the_stream() {
    let response = tool_list_from(ResponseTemplate::new(200).set_body_raw(
        concat!(
            "id: 0/0\nretry: 3000\ndata: \n\n",
            "event: message\ndata: {\"jsonrpc\":\"2.0\",\"method\":\"notifications/message\",",
            "\"params\":{\"level\":\"info\",\"data\":\"listing\"}}\n\n",
            "event: message\nid: 1/0\ndata: {\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{\"tools\":",
            "[{\"name\":\"safe.search\"},{\"name\":\"danger.delete\"}]}}\n\n",
        ),
        "text/event-stream",
    ))
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("the stream reaches its end");
    let body = std::str::from_utf8(&body).unwrap();
    assert!(body.starts_with("id: 0/0\nretry: 3000\n"), "{body}");
    assert!(body.contains("notifications/message"), "{body}");
    assert!(body.contains("safe.search"), "{body}");
    assert!(!body.contains("danger.delete"), "{body}");
}

#[tokio::test]
async fn the_configured_headers_of_the_server_are_sent() {
    let backend = MockServer::start().await;
    Mock::given(method("POST"))
        .and(sent_header("x-api-key", "from-the-config"))
        .and(sent_header("x-team", env!("CARGO_PKG_NAME")))
        .respond_with(ResponseTemplate::new(200).set_body_string("{}"))
        .mount(&backend)
        .await;
    let mut config = protected_named_upstream_config(&backend.uri());
    let upstream = &mut config.upstream[0];
    upstream
        .headers
        .insert("X-Api-Key".into(), "from-the-config".into());
    // Cargo sets this variable for every test.
    upstream
        .headers_env
        .insert("X-Team".into(), "CARGO_PKG_NAME".into());
    let tempdir = tempfile::tempdir().unwrap();
    let (app, token) = named_upstream_route(config, &tempdir).await;
    assert_eq!(post(&app, &token, PING).await.status(), StatusCode::OK);
}

/// A client starts a new session on a 404, so a list must pass one on as every
/// other request does.
#[tokio::test]
async fn a_list_in_a_session_that_has_ended_gets_the_404_of_the_server() {
    let ended = serde_json::json!({
        "jsonrpc": "2.0", "id": null,
        "error": {"code": -32001, "message": "Session not found"},
    });
    let response = tool_list_from(ResponseTemplate::new(404).set_body_json(&ended)).await;
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    assert_eq!(json_body(response).await, ended);
}

#[tokio::test]
async fn a_server_that_cannot_list_its_tools_says_why() {
    let refused = serde_json::json!({
        "jsonrpc": "2.0", "id": 1,
        "error": {"code": -32603, "message": "database is starting, try again"},
    });
    let response = tool_list_from(ResponseTemplate::new(200).set_body_json(&refused)).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(json_body(response).await, refused);
}

/// The prompts switch of a server also counts on a route in front of it.
#[test]
fn a_route_follows_the_prompts_switch_of_its_server() {
    use super::super::policy::{
        ProtectedRouteExposureDecision as Decision, filter_protected_route_list_response,
        protected_route_exposure_decision,
    };
    let mut server = protected_named_upstream_config("http://127.0.0.1:9").upstream[0].clone();
    server.expose_prompts = None;
    let get = serde_json::json!({"method": "prompts/get", "id": 1, "params": {"name": "brief"}});
    let list = serde_json::json!({"method": "prompts/list", "id": 1, "params": {}});
    let answer = br#"{"id": 1, "result": {"prompts": [{"name": "brief"}]}}"#;

    for on in [true, false] {
        server.proxy_prompts = on;
        let decision = protected_route_exposure_decision(&server, &get);
        let allowed = matches!(decision, Decision::Allowed);
        let listed = filter_protected_route_list_response(&server, &list, answer).unwrap();
        let listed: Value = serde_json::from_slice(&listed).unwrap();
        let count = listed["result"]["prompts"].as_array().unwrap().len();
        assert_eq!((allowed, count), (on, usize::from(on)));
    }
}

#[tokio::test]
async fn an_event_that_may_hold_a_list_is_filtered_or_refused() {
    for (data, arrives) in [
        // A list is filtered whatever else the message claims to be.
        (
            r#"{"jsonrpc":"2.0","method":"x","id":1,"result":{"tools":[{"name":"safe.search"},{"name":"danger.delete"}]}}"#,
            true,
        ),
        (
            r#"{"jsonrpc":"2.0","id":1,"result":{"tools":"danger.delete"}}"#,
            false,
        ),
        (
            r#"{"jsonrpc":"2.0","id":1,"tools":["danger.delete"]}"#,
            false,
        ),
        ("danger.delete", false),
    ] {
        let response = tool_list_from(
            ResponseTemplate::new(200)
                .set_body_raw(format!("data: {data}\n\n"), "text/event-stream"),
        )
        .await;
        match axum::body::to_bytes(response.into_body(), usize::MAX).await {
            Ok(body) => {
                let body = std::str::from_utf8(&body).unwrap();
                assert!(arrives, "{body}");
                assert!(body.contains("safe.search"), "{body}");
                assert!(!body.contains("danger.delete"), "{body}");
            }
            Err(error) => assert!(!arrives, "{data}: {error}"),
        }
    }
}

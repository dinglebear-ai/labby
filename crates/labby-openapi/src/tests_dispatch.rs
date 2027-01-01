//! Dispatch happy/unknown/canary tests.
//!
//! These build a `SpecEntry` DIRECTLY (bypassing `OpenApiRegistry::load`) so the
//! `OperationHandle.base_url` can point at the wiremock server without tripping
//! the SSRF guard (127.0.0.1 is private). The SSRF guard itself is unit-tested in
//! `tests_ssrf.rs`; here we exercise dispatch logic in isolation.

use std::collections::HashMap;

use serde_json::json;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use crate::config::OpenApiCredential;
use crate::dispatch::{
    dispatch_openapi_call as dispatch_openapi_call_hardened,
    dispatch_openapi_call_no_ssrf as dispatch_openapi_call,
};
use crate::registry::{OpenApiRegistry, OperationHandle, SpecEntry};

/// Build a single-op registry whose base_url is `base` (the mock URI) — bypassing
/// the SSRF guard so loopback dispatch can be tested in isolation.
fn registry_from_handle(label: &str, op: OperationHandle) -> OpenApiRegistry {
    let mut operations = HashMap::new();
    operations.insert(op.operation_id.clone(), op);
    let mut inner = HashMap::new();
    inner.insert(
        label.to_string(),
        SpecEntry {
            operations,
            #[cfg(feature = "mcp-registry")]
            mcp: Default::default(),
        },
    );
    OpenApiRegistry::from_map_for_test(inner)
}

fn get_user_handle(base: &str, credential: Option<OpenApiCredential>) -> OperationHandle {
    OperationHandle {
        operation_id: "getUser".into(),
        method: reqwest::Method::GET,
        path_template: "/users/{id}".into(),
        base_url: base.parse().unwrap(),
        credential,
        oauth_upstream: None,
    }
}

/// A dispatch client that does NOT apply the SSRF pin, so wiremock on 127.0.0.1
/// is reachable. Production uses `build_dispatch_client` + the per-request pin.
fn loopback_client() -> reqwest::Client {
    // See http.rs::base_builder() for why this call is needed under
    // "rustls-no-provider" -- this test module builds its own client rather
    // than reusing base_builder(), so it needs its own install.
    drop(rustls::crypto::ring::default_provider().install_default());
    reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(std::time::Duration::from_secs(5))
        .build()
        .unwrap()
}

#[tokio::test]
async fn happy_path_calls_allowed_operation() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/users/7"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "id": "7" })))
        .mount(&server)
        .await;

    let reg = registry_from_handle("vendor", get_user_handle(&server.uri(), None));
    let out = dispatch_openapi_call(
        &reg,
        &loopback_client(),
        "vendor",
        "getUser",
        json!({ "id": "7" }),
    )
    .await
    .unwrap();
    assert_eq!(out["id"], "7");
}

#[tokio::test]
async fn credential_injected_server_side() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/users/7"))
        .and(wiremock::matchers::header(
            "authorization",
            "Bearer tok-abc",
        ))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "id": "7" })))
        .mount(&server)
        .await;

    let handle = get_user_handle(
        &server.uri(),
        Some(OpenApiCredential::BearerToken("tok-abc".into())),
    );
    let reg = registry_from_handle("vendor", handle);
    // The params never carry the token — it is injected after the sandbox boundary.
    let out = dispatch_openapi_call(
        &reg,
        &loopback_client(),
        "vendor",
        "getUser",
        json!({ "id": "7" }),
    )
    .await
    .unwrap();
    assert_eq!(out["id"], "7");
}

#[tokio::test]
async fn a_per_request_credential_sees_the_finished_request() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/users/7"))
        .and(wiremock::matchers::header("x-proof", "GET /users/7"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "id": "7" })))
        .mount(&server)
        .await;
    let credential = OpenApiCredential::PerRequest(std::sync::Arc::new(|request| {
        Box::pin(async move {
            let (client, request) = request.build_split();
            let mut request = request?;
            let proof = format!("{} {}", request.method(), request.url().path());
            request
                .headers_mut()
                .insert("x-proof", proof.parse().unwrap());
            client.execute(request).await
        })
    }));
    let reg = registry_from_handle("vendor", get_user_handle(&server.uri(), Some(credential)));
    let out = dispatch_openapi_call(
        &reg,
        &loopback_client(),
        "vendor",
        "getUser",
        json!({ "id": "7" }),
    )
    .await
    .unwrap();
    assert_eq!(out["id"], "7");
}

#[tokio::test]
async fn subject_scoped_operation_fails_closed_without_resolved_credential() {
    let server = MockServer::start().await;
    let mut handle = get_user_handle(&server.uri(), None);
    handle.oauth_upstream = Some("vendor-oauth".into());
    let reg = registry_from_handle("vendor", handle);
    let err = dispatch_openapi_call_hardened(
        &reg,
        &loopback_client(),
        "vendor",
        "getUser",
        json!({ "id": "7" }),
    )
    .await
    .unwrap_err();
    assert_eq!(err.kind(), "forbidden");
    assert!(matches!(
        err,
        crate::error::OpenApiError::CallerCredentialRequired { .. }
    ));
}

#[tokio::test]
async fn unknown_operation_returns_unknown_action() {
    let server = MockServer::start().await;
    let reg = registry_from_handle("vendor", get_user_handle(&server.uri(), None));
    let err = dispatch_openapi_call(
        &reg,
        &loopback_client(),
        "vendor",
        "deleteUser",
        json!({ "id": "7" }),
    )
    .await
    .unwrap_err();
    assert_eq!(err.kind(), "unknown_action");
}

#[tokio::test]
async fn unknown_label_returns_unknown_instance() {
    let err = dispatch_openapi_call(
        &OpenApiRegistry::default(),
        &loopback_client(),
        "nope",
        "getUser",
        json!({}),
    )
    .await
    .unwrap_err();
    assert_eq!(err.kind(), "unknown_instance");
}

#[tokio::test]
async fn upstream_error_body_never_leaks_into_error() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/users/7"))
        .respond_with(
            ResponseTemplate::new(500).set_body_string("CANARY-9f3b-SECRET internal detail"),
        )
        .mount(&server)
        .await;

    let reg = registry_from_handle("vendor", get_user_handle(&server.uri(), None));
    let err = dispatch_openapi_call(
        &reg,
        &loopback_client(),
        "vendor",
        "getUser",
        json!({ "id": "7" }),
    )
    .await
    .unwrap_err();
    let tool_err: labby_runtime::error::ToolError = err.clone().into();
    for s in [
        format!("{err}"),
        format!("{err:?}"),
        format!("{tool_err:?}"),
        serde_json::to_string(&tool_err).unwrap(),
    ] {
        assert!(
            !s.contains("CANARY-9f3b-SECRET"),
            "response body leaked: {s}"
        );
    }
}

#[tokio::test]
async fn path_param_traversal_token_is_rejected() {
    // A `..`-valued path param must NOT be able to strip the base-path prefix via
    // Url::join dot-segment normalization. It is rejected before any request.
    let server = MockServer::start().await;
    let handle = get_user_handle(&server.uri(), None);
    let reg = registry_from_handle("vendor", handle);
    let err = dispatch_openapi_call(
        &reg,
        &loopback_client(),
        "vendor",
        "getUser",
        json!({ "id": ".." }),
    )
    .await
    .unwrap_err();
    assert_eq!(
        err.kind(),
        "invalid_param",
        "traversal token must be rejected"
    );
}

#[tokio::test]
async fn path_param_non_scalar_is_rejected() {
    let server = MockServer::start().await;
    let reg = registry_from_handle("vendor", get_user_handle(&server.uri(), None));
    let err = dispatch_openapi_call(
        &reg,
        &loopback_client(),
        "vendor",
        "getUser",
        json!({ "id": { "$oid": "deadbeef" } }),
    )
    .await
    .unwrap_err();
    assert_eq!(
        err.kind(),
        "invalid_param",
        "non-scalar path param must be rejected"
    );
}

#[tokio::test]
async fn base_path_prefix_is_preserved_in_request() {
    // With a base_url carrying a path prefix, the operation's path template is
    // appended under it — a normal call reaches `/tenant-A/v1/users/7`, proving
    // the prefix is not stripped for legitimate values.
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/tenant-A/v1/users/7"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "id": "7" })))
        .mount(&server)
        .await;

    let handle = OperationHandle {
        operation_id: "getUser".into(),
        method: reqwest::Method::GET,
        path_template: "/users/{id}".into(),
        base_url: format!("{}/tenant-A/v1", server.uri()).parse().unwrap(),
        credential: None,
        oauth_upstream: None,
    };
    let reg = registry_from_handle("vendor", handle);
    let out = dispatch_openapi_call(
        &reg,
        &loopback_client(),
        "vendor",
        "getUser",
        json!({ "id": "7" }),
    )
    .await
    .unwrap();
    assert_eq!(out["id"], "7");
}

#[tokio::test]
async fn typed_write_sends_only_body_fields_to_the_configured_base_path() {
    let server = MockServer::start().await;
    Mock::given(method("PATCH"))
        .and(path("/tenant/v1/items/item-7"))
        .and(wiremock::matchers::header("x-catalog-key", "fixture-key"))
        .and(wiremock::matchers::body_json(json!({
            "title": "Updated item",
            "published": false,
            "quantity": 4
        })))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "id": "item-7",
            "updated": true
        })))
        .expect(1)
        .mount(&server)
        .await;

    let reg = registry_from_handle(
        "catalog",
        OperationHandle {
            operation_id: "updateItem".into(),
            method: reqwest::Method::PATCH,
            path_template: "/items/{id}".into(),
            base_url: format!("{}/tenant/v1", server.uri()).parse().unwrap(),
            credential: Some(OpenApiCredential::ApiKey {
                header: "x-catalog-key".into(),
                value: "fixture-key".into(),
            }),
            oauth_upstream: None,
        },
    );
    let out = dispatch_openapi_call(
        &reg,
        &loopback_client(),
        "catalog",
        "updateItem",
        json!({"id":"item-7","title":"Updated item","published":false,"quantity":4}),
    )
    .await
    .unwrap();
    assert_eq!(out, json!({"id":"item-7","updated":true}));
}

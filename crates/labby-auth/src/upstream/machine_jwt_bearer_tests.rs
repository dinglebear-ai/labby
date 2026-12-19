//! Request building and token validation for Labby's workload JWT-bearer grant.

use std::collections::{BTreeMap, HashSet};

use serde_json::json;

use super::{JwtBearerError, JwtBearerGrant, token_from_response};

const ISSUER: &str = "https://as.example";
const TOKEN: &str = "https://as.example/token";
const RESOURCE: &str = "https://mcp.example/mcp";

fn grant(client: &str, assertion: &str) -> JwtBearerGrant {
    JwtBearerGrant::new(ISSUER, TOKEN, client, RESOURCE, assertion)
}

fn requested(scopes: &[&str]) -> HashSet<String> {
    scopes.iter().map(|s| (*s).to_owned()).collect()
}

fn respond(
    status: u16,
    body: serde_json::Value,
    scopes: &[&str],
) -> Result<super::WorkloadToken, JwtBearerError> {
    token_from_response(
        status,
        &serde_json::to_vec(&body).unwrap(),
        RESOURCE,
        requested(scopes),
    )
}

#[test]
fn request_carries_bound_assertion_and_public_client_id() {
    let request = grant("workload", "external-assertion")
        .with_scopes(["files.read"])
        .request()
        .unwrap();
    assert_eq!(request.method(), oauth2::http::Method::POST);
    assert_eq!(request.uri(), TOKEN);
    assert_eq!(
        request.headers()["content-type"],
        "application/x-www-form-urlencoded"
    );
    let form: BTreeMap<_, _> = url::form_urlencoded::parse(request.body())
        .into_owned()
        .collect();
    assert_eq!(
        form["grant_type"],
        "urn:ietf:params:oauth:grant-type:jwt-bearer"
    );
    assert_eq!(form["assertion"], "external-assertion");
    assert_eq!(form["resource"], RESOURCE);
    assert_eq!(form["scope"], "files.read");
    assert_eq!(form["client_id"], "workload");
    assert!(!form.contains_key("client_secret"));
    assert!(!form.contains_key("client_assertion"));
}

#[test]
fn request_without_scopes_omits_scope() {
    let request = grant("workload", "assertion").request().unwrap();
    let form: BTreeMap<_, _> = url::form_urlencoded::parse(request.body())
        .into_owned()
        .collect();
    assert!(!form.contains_key("scope"));
}

#[test]
fn debug_output_hides_the_assertion() {
    assert!(!format!("{:?}", grant("workload", "external-assertion")).contains("external"));
}

#[test]
fn invalid_endpoints_identity_or_scopes_never_build_a_request() {
    let insecure = JwtBearerGrant::new(
        ISSUER,
        "http://untrusted.example/token",
        "workload",
        RESOURCE,
        "assertion",
    );
    let userinfo = JwtBearerGrant::new(
        ISSUER,
        "https://user:pass@as.example/token",
        "workload",
        RESOURCE,
        "assertion",
    );
    let loopback = JwtBearerGrant::new(
        "http://127.0.0.1:9/",
        "http://localhost:9/token",
        "workload",
        "http://[::1]:9/mcp",
        "assertion",
    );
    assert!(loopback.request().is_ok());
    for case in [
        insecure,
        userinfo,
        grant("", "assertion"),
        grant("workload", " "),
        grant("workload", "assertion").with_scopes(["files.read", "files.read"]),
        grant("workload", "assertion").with_scopes(["files\tread"]),
        grant("workload", "assertion").with_scopes([""]),
    ] {
        assert!(matches!(
            case.request(),
            Err(JwtBearerError::InvalidRequest(_))
        ));
    }
}

#[test]
fn valid_bearer_keeps_granted_scopes_and_lifetime() {
    let token = respond(
        200,
        json!({"access_token":"workload-token","token_type":"bearer","expires_in":120,
            "scope":"files.read","resource":[RESOURCE]}),
        &["files.read", "files.write"],
    )
    .unwrap();
    assert_eq!(token.access_token, "workload-token");
    assert_eq!(token.expires_in, Some(std::time::Duration::from_secs(120)));
    assert_eq!(token.scopes, requested(&["files.read"]));
}

#[test]
fn omitted_scope_means_the_requested_scopes() {
    let token = respond(
        200,
        json!({"access_token":"t","token_type":"Bearer","expires_in":60}),
        &["read"],
    )
    .unwrap();
    assert_eq!(token.scopes, requested(&["read"]));
}

#[test]
fn token_scope_may_not_exceed_requested_scope() {
    // Unlike EMA, an unattended workload grant has no user consent to widen.
    let error = respond(
        200,
        json!({"access_token":"t","token_type":"Bearer","scope":"files.read admin"}),
        &["files.read"],
    )
    .unwrap_err();
    assert!(matches!(error, JwtBearerError::InvalidResponse(_)));
}

#[test]
fn malformed_or_unbound_tokens_are_rejected() {
    for body in [
        json!({"access_token":"t","token_type":"Bearer","resource":"https://wrong.example"}),
        json!({"access_token":"t","token_type":"Bearer","resource":[RESOURCE, "https://other.example"]}),
        json!({"access_token":"t","token_type":"DPoP"}),
        json!({"access_token":" ","token_type":"Bearer"}),
        json!({"access_token":"t","token_type":"Bearer","refresh_token":"r"}),
        json!({"access_token":"t","token_type":"Bearer","expires_in":0}),
        json!({"access_token":"t","token_type":"Bearer","scope":"read read"}),
        json!({"access_token":"t","token_type":"Bearer","authorization_details":[{}]}),
        json!({"token_type":"Bearer"}),
    ] {
        assert!(
            matches!(
                respond(200, body.clone(), &["read"]),
                Err(JwtBearerError::InvalidResponse(_))
            ),
            "{body}"
        );
    }
}

#[test]
fn rejections_keep_only_sanitized_codes() {
    assert_eq!(
        respond(
            400,
            json!({"error":"invalid_grant","error_description":"secret-provider-detail"}),
            &[]
        )
        .unwrap_err(),
        JwtBearerError::InvalidGrant
    );
    for code in ["invalid_scope", "unauthorized_client", "invalid_target"] {
        let error = respond(
            400,
            json!({"error":code,"error_description":"secret-provider-detail"}),
            &[],
        )
        .unwrap_err();
        assert_eq!(error.reason(), (code, Some(400)));
        assert!(!format!("{error:?}").contains("secret-provider-detail"));
    }
    let error = respond(503, json!({"error":"made-up"}), &[]).unwrap_err();
    assert_eq!(error.reason(), ("OAuth token request rejected", Some(503)));
}

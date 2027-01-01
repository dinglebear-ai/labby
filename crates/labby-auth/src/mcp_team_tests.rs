use super::*;
use crate::config::{AuthConfig, AuthMode, InboundProviderKind, McpTeamConfig};
use serde_json::json;

fn config() -> McpTeamConfig {
    McpTeamConfig {
        mcp: LinearMcpLogin {
            upstream: "team-worker".into(),
            url: Url::parse("https://worker.example.test/mcp").unwrap(),
        },
        issuer_url: Url::parse("https://worker.example.test").unwrap(),
    }
}

fn profile() -> serde_json::Value {
    json!({"ok":true,"status":200,"data":{"authenticated":true,"user":{
        "id":"native-123","email":" Person@Example.Test ","emailVerified":true,
        "active":true,"isAgent":false,"role":"admin"
    }}})
}

#[test]
fn team_identity_is_stable_and_namespaced_to_exact_resource() {
    let staff = config();
    let user = team_profile(Some(profile())).unwrap();
    let (subject, email) = user.verified(Some(&staff), None).unwrap();
    assert_eq!(email, "person@example.test");
    assert_eq!(
        subject,
        "mcp-team:https://worker.example.test/mcp:native-123"
    );
    let mut auth = AuthConfig {
        mode: AuthMode::OAuth,
        inbound_provider: Some(InboundProviderKind::McpTeam),
        mcp_team: Some(staff.clone()),
        ..AuthConfig::default()
    };
    assert!(
        crate::verified_identity::verified_browser_session_identity(
            staff.identity_issuer(),
            &subject,
            &auth
        )
        .is_ok()
    );
    auth.mcp_team
        .as_mut()
        .unwrap()
        .mcp
        .url
        .set_path("/different");
    assert!(
        crate::verified_identity::verified_browser_session_identity(
            staff.identity_issuer(),
            &subject,
            &auth
        )
        .is_err()
    );
    assert!(
        crate::verified_identity::verified_browser_session_identity(
            crate::linear::LINEAR_ISSUER,
            &subject,
            &auth
        )
        .is_err()
    );
}

#[test]
fn team_profile_requires_all_native_verification_facts() {
    let staff = config();
    for field in ["ok", "status"] {
        let mut v = profile();
        v.as_object_mut().unwrap().remove(field);
        assert!(team_profile(Some(v)).is_err());
    }
    for (field, bad) in [
        ("id", json!("")),
        ("id", json!("not valid")),
        ("id", json!(42)),
        ("email", json!("not-an-email")),
        ("emailVerified", json!(false)),
        ("active", json!(false)),
        ("isAgent", json!(true)),
    ] {
        let mut v = profile();
        v["data"]["user"][field] = bad;
        assert!(
            team_profile(Some(v))
                .and_then(|user| user.verified(Some(&staff), None))
                .is_err(),
            "{field}"
        );
        let mut v = profile();
        v["data"]["user"].as_object_mut().unwrap().remove(field);
        assert!(team_profile(Some(v)).is_err(), "{field}");
    }
    for (pointer, bad) in [
        ("/ok", json!(false)),
        ("/status", json!(401)),
        ("/data/authenticated", json!(false)),
    ] {
        let mut v = profile();
        *v.pointer_mut(pointer).unwrap() = bad;
        assert!(team_profile(Some(v)).is_err());
    }
    assert!(
        team_profile(Some(
            json!({"id":"native-123","email":"person@example.test"})
        ))
        .is_err()
    );
    assert!(team_profile(None).is_err());
}

#[test]
fn explicit_staff_policy_rejects_unsafe_identity_authorities_and_domain_admission() {
    let staff = config();
    assert!(staff.validate().is_ok());
    for invalid in [
        "http://worker.example.test",
        "https://elsewhere.example.test",
        "https://worker.example.test/?identity=other",
        "https://worker.example.test/issuer/",
    ] {
        let mut changed = staff.clone();
        changed.issuer_url = Url::parse(invalid).unwrap();
        assert!(changed.validate().is_err());
    }
    let mut auth = AuthConfig {
        mode: AuthMode::OAuth,
        mcp_team: Some(staff),
        ..AuthConfig::default()
    };
    assert!(auth.resolved_inbound_provider().is_err());
    auth.inbound_provider = Some(InboundProviderKind::McpTeam);
    assert_eq!(
        auth.resolved_inbound_provider().unwrap(),
        InboundProviderKind::McpTeam
    );
    auth.allowed_email_domains.push("example.test".into());
    assert!(auth.resolved_inbound_provider().is_err());
    auth.allowed_email_domains.clear();
    auth.viewer_email_domains.push("example.test".into());
    assert!(auth.resolved_inbound_provider().is_err());
}

#[tokio::test]
async fn team_worker_profile_is_requested_with_the_exchanged_grant() {
    use wiremock::{
        Mock, MockServer, Request, ResponseTemplate,
        matchers::{body_string_contains, method, path},
    };
    let server = MockServer::start().await;
    let origin = server.uri();
    // Loopback test fixture only. Production constructor requires HTTPS.
    let staff = McpTeamConfig {
        mcp: LinearMcpLogin {
            upstream: "team-test".into(),
            url: Url::parse(&format!("{origin}/mcp")).unwrap(),
        },
        issuer_url: Url::parse(&origin).unwrap(),
    };
    let redirect = Url::parse("https://labby.example.test/auth/mcp-team/callback").unwrap();
    crate::provider_http::install_rustls_default_once();
    let mut login = McpLogin::new(
        staff.mcp.clone(),
        redirect,
        tests::test_key(),
        reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .unwrap(),
    );
    login.mcp_team = Some(staff);
    Mock::given(method("GET"))
        .and(path("/.well-known/oauth-authorization-server"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "issuer":origin,
            "authorization_endpoint":format!("{origin}/authorize"),
            "token_endpoint":format!("{origin}/token"),
            "registration_endpoint":format!("{origin}/register"),
            "code_challenge_methods_supported":["S256"]
        })))
        .mount(&server)
        .await;
    Mock::given(method("POST")).and(path("/register")).respond_with(
        ResponseTemplate::new(201).set_body_json(json!({
            "client_id":"fixture-client", "redirect_uris":["https://labby.example.test/auth/mcp-team/callback"],
            "token_endpoint_auth_method":"none"
        }))
    ).expect(1).mount(&server).await;
    Mock::given(method("POST"))
        .and(path("/token"))
        .and(body_string_contains("client_id=fixture-client"))
        .and(body_string_contains("code_verifier=fixture-verifier"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "access_token":"synthetic-worker-grant","token_type":"Bearer","expires_in":300
        })))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("POST")).and(path("/mcp"))
        .respond_with(|request:&Request| {
            let body:serde_json::Value=serde_json::from_slice(&request.body).unwrap();
            if !request.headers.get("authorization").is_some_and(|h| h=="Bearer synthetic-worker-grant") {
                return ResponseTemplate::new(401);
            }
            let result=match body["method"].as_str() {
                Some("initialize")=>json!({"protocolVersion":body["params"]["protocolVersion"],"capabilities":{"tools":{}},"serverInfo":{"name":"fixture","version":"1"}}),
                Some("tools/call") if body["params"]["name"]=="get_current_user" && body["params"]["arguments"]==json!({})=>json!({"content":[],"structuredContent":profile()}),
                _ if body.get("id").is_none()=>return ResponseTemplate::new(202),
                _=>return ResponseTemplate::new(200).set_body_json(json!({"jsonrpc":"2.0","id":body["id"],"error":{"code":-32601,"message":"unexpected fixture request"}}))
            };
            ResponseTemplate::new(200).set_body_json(json!({"jsonrpc":"2.0","id":body["id"],"result":result}))
        }).mount(&server).await;
    let request = AuthorizeUrlRequest {
        scope: "lab".into(),
        state: "fixture-state".into(),
        code_challenge: "fixture-challenge".into(),
        code_challenge_method: "S256".into(),
        offline_access: false,
        force_consent: false,
    };
    let url = login.authorize_url(&request).await.unwrap();
    assert_eq!(
        url.query_pairs()
            .find(|(key, _)| key == "resource")
            .unwrap()
            .1,
        format!("{origin}/mcp")
    );
    let exchange = login
        .exchange_code("fixture-code", "fixture-verifier", None)
        .await
        .unwrap();
    assert_eq!(
        exchange.subject,
        format!("mcp-team:{origin}/mcp:native-123")
    );
    assert_eq!(exchange.email.as_deref(), Some("person@example.test"));
    assert_eq!(exchange.email_verified, Some(true));
    assert!(exchange.upstream_grant.is_some());
    assert_eq!(exchange.access_token, "");
}

#[tokio::test]
async fn mcp_team_rejects_metadata_with_a_different_issuer_before_registration() {
    use wiremock::{
        Mock, MockServer, ResponseTemplate,
        matchers::{method, path},
    };
    let server = MockServer::start().await;
    let origin = server.uri();
    let staff = McpTeamConfig {
        mcp: LinearMcpLogin {
            upstream: "team-fixture".into(),
            url: Url::parse(&format!("{origin}/mcp")).unwrap(),
        },
        issuer_url: Url::parse(&origin).unwrap(),
    };
    crate::provider_http::install_rustls_default_once();
    let mut login = McpLogin::new(
        staff.mcp.clone(),
        Url::parse("https://labby.example.test/auth/mcp-team/callback").unwrap(),
        tests::test_key(),
        reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .unwrap(),
    );
    login.mcp_team = Some(staff);
    Mock::given(method("GET"))
        .and(path("/.well-known/oauth-authorization-server"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "issuer":format!("{origin}/another-issuer"),
            "authorization_endpoint":format!("{origin}/authorize"),
            "token_endpoint":format!("{origin}/token"),
            "registration_endpoint":format!("{origin}/register"),
            "code_challenge_methods_supported":["S256"]
        })))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/register"))
        .respond_with(ResponseTemplate::new(400))
        .expect(0)
        .mount(&server)
        .await;
    assert!(matches!(
        login.registration().await,
        Err(AuthError::Config(_))
    ));
}

#[test]
fn mcp_team_subject_namespace_does_not_reserve_opaque_oidc_subjects() {
    use crate::config::OidcConfig;
    use crate::jwt::AccessClaims;
    let issuer = "https://oidc.example.test";
    let auth = AuthConfig {
        mode: AuthMode::OAuth,
        inbound_provider: Some(InboundProviderKind::Oidc),
        oidc: Some(OidcConfig {
            issuer_url: Url::parse(issuer).unwrap(),
            client_id: "fixture-client".into(),
        }),
        ..AuthConfig::default()
    };
    let subject = "mcp-team:opaque-from-another-provider";
    let expected = crate::PrincipalLink::External {
        issuer: issuer.into(),
        subject: subject.into(),
    };
    assert_eq!(
        crate::verified_identity::verified_browser_session_identity(issuer, subject, &auth)
            .unwrap()
            .principal_link(),
        &expected
    );
    let claims = AccessClaims {
        iss: "https://labby.example.test".into(),
        identity_issuer: Some(issuer.into()),
        sub: subject.into(),
        ..AccessClaims::default()
    };
    assert_eq!(
        crate::verified_identity::verified_identity_from_access_claims(&claims, &auth)
            .unwrap()
            .principal_link(),
        &expected
    );

    let team = config();
    let team_auth = AuthConfig {
        mode: AuthMode::OAuth,
        inbound_provider: Some(InboundProviderKind::McpTeam),
        mcp_team: Some(team.clone()),
        ..AuthConfig::default()
    };
    let mut claims = AccessClaims {
        iss: "https://labby.example.test".into(),
        identity_issuer: Some(team.identity_issuer().into()),
        sub: team.subject("native-123").unwrap(),
        ..AccessClaims::default()
    };
    assert!(
        crate::verified_identity::verified_identity_from_access_claims(&claims, &team_auth).is_ok()
    );
    claims.sub = subject.into();
    assert!(
        crate::verified_identity::verified_identity_from_access_claims(&claims, &team_auth)
            .is_err()
    );
}

#[tokio::test]
async fn verified_team_admins_keep_their_own_identity_grants() {
    crate::provider_http::install_rustls_default_once();
    let staff = config();
    let key = tests::test_key();
    let mut login = McpLogin::new(
        staff.mcp.clone(),
        Url::parse("https://labby.example.test/auth/mcp-team/callback").unwrap(),
        key,
        reqwest::Client::new(),
    );
    login.mcp_team = Some(staff.clone());
    let dir = tempfile::tempdir().unwrap();
    let store = SqliteStore::open(dir.path().join("auth.db")).await.unwrap();
    for (subject, client_id) in [
        (
            "mcp-team:https://worker.example.test/mcp:member-one",
            "client-one",
        ),
        (
            "mcp-team:https://worker.example.test/mcp:member-two",
            "client-two",
        ),
    ] {
        login
            .save_grant(
                &store,
                subject,
                "lab lab:admin",
                UpstreamGrant {
                    client_id: client_id.into(),
                    issuer: Some(staff.issuer_url.to_string()),
                    token: json!({"access_token":"fixture","token_type":"Bearer","expires_in":3600}),
                },
            )
            .await
            .unwrap();
    }
    for (subject, client_id) in [
        (
            "mcp-team:https://worker.example.test/mcp:member-one",
            "client-one",
        ),
        (
            "mcp-team:https://worker.example.test/mcp:member-two",
            "client-two",
        ),
    ] {
        let credential = store
            .find_upstream_oauth_credentials("team-worker", subject)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(credential.client_id, client_id);
    }
    assert!(
        store
            .find_upstream_oauth_credentials("team-worker", GATEWAY_SUBJECT)
            .await
            .unwrap()
            .is_none()
    );
}

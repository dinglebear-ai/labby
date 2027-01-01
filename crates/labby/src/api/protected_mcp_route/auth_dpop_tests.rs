use axum::http::StatusCode;
use labby_auth::dpop::ProofKey;
use labby_auth::jwt::{AccessClaims, Confirmation};
use labby_runtime::mcp_extensions::{ExtensionSwitch, McpExtensionsPreferences, install, restore};

use super::*;

const RESOURCE: &str = "https://tools.example.com/team/mcp";

/// A protected route has an address of its own, and the proof names that one.
#[tokio::test]
async fn a_protected_route_takes_a_bound_token_only_with_its_proof() {
    let directory = crate::access::test_support::secure_tempdir();
    let auth = labby_auth::state::AuthState::new(labby_auth::config::AuthConfig {
        mode: labby_auth::config::AuthMode::OAuth,
        public_url: Some("https://lab.example.com".parse().unwrap()),
        sqlite_path: directory.path().join("auth.db"),
        key_path: directory.path().join("auth-key.pem"),
        google: labby_auth::config::GoogleConfig {
            client_id: "client".into(),
            client_secret: "secret".into(),
            ..Default::default()
        },
        token_encryption_key: Some(
            labby_auth::at_rest::TokenEncryptionKey::from_encoded(&"11".repeat(32)).unwrap(),
        ),
        ..Default::default()
    })
    .await
    .unwrap();
    let route: crate::config::ProtectedMcpRouteConfig = serde_json::from_value(serde_json::json!({
        "name": "team", "enabled": true, "public_host": "tools.example.com",
        "public_path": "/team/mcp", "scopes": ["mcp:read"],
        "target": {"kind": "gateway_subset", "upstreams": ["one"]},
    }))
    .unwrap();
    let key = ProofKey::from_scalar(&[7; 32]).unwrap();
    let token = |cnf| {
        let claims = AccessClaims {
            iss: "https://lab.example.com".into(),
            sub: "someone".into(),
            aud: RESOURCE.into(),
            exp: 4_102_444_800,
            iat: 1_700_000_000,
            jti: "id".into(),
            scope: "mcp:read".into(),
            azp: "client".into(),
            cnf,
            ..Default::default()
        };
        auth.signing_keys.issue_access_token(&claims).unwrap()
    };
    let bound = token(Some(Confirmation {
        jkt: key.thumbprint(),
    }));
    let bearer = token(None);
    let authenticate = async |authorization: String, proof: Option<String>| {
        let mut request = Request::post("/team/mcp").header(header::AUTHORIZATION, authorization);
        if let Some(proof) = proof {
            request = request.header("DPoP", proof);
        }
        let mut request = request.body(Body::empty()).unwrap();
        authenticate_protected_route_request(
            &mut request,
            &route,
            Some(&auth),
            None,
            None,
            Some("static-token"),
            &["mcp:read".into()],
        )
        .await
        .map(|_| ())
        .map_err(|response| {
            let challenges = response.headers().get_all(header::WWW_AUTHENTICATE);
            let challenges: Vec<String> = challenges
                .iter()
                .map(|value| value.to_str().unwrap().to_owned())
                .collect();
            (response.status(), challenges)
        })
    };
    let prove = |url: &str| key.prove("POST", url, Some(&bound), None);

    // Bound tokens stay bound while the setting is off, and others work as ever.
    assert!(
        authenticate(format!("DPoP {bound}"), prove(RESOURCE))
            .await
            .is_ok()
    );
    assert!(authenticate(format!("Bearer {bearer}"), None).await.is_ok());
    assert!(
        authenticate("Bearer static-token".into(), None)
            .await
            .is_ok()
    );
    let (_, challenges) = authenticate("Bearer wrong".into(), None).await.unwrap_err();
    assert_eq!(challenges.len(), 1);

    let before = install(&McpExtensionsPreferences {
        dpop: ExtensionSwitch {
            enabled: Some(true),
        },
        ..Default::default()
    });
    assert!(authenticate(format!("Bearer {bearer}"), None).await.is_ok());
    for (authorization, proof, error) in [
        (format!("Bearer {bound}"), None, "invalid_token"),
        (format!("DPoP {bound}"), None, "invalid_dpop_proof"),
        (
            format!("DPoP {bound}"),
            prove("https://other.example.com/team/mcp"),
            "invalid_dpop_proof",
        ),
        ("DPoP static-token".into(), prove(RESOURCE), "invalid_token"),
    ] {
        let (status, challenges) = authenticate(authorization, proof).await.unwrap_err();
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        assert!(
            challenges[1].starts_with(&format!("DPoP error=\"{error}\"")),
            "{challenges:?}"
        );
    }
    restore(before);
}

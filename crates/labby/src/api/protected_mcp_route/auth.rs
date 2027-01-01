//! Authentication, challenge mapping, and credential binding for protected MCP routes.

use crate::api::error::ApiError;
use crate::api::router_middleware::derive_actor_key;
use crate::config::ProtectedMcpRouteEffectiveTarget;
use crate::dispatch::error::ToolError;
use axum::{
    body::Body,
    http::{HeaderValue, Request, header},
    response::IntoResponse,
};
use labby_auth::dpop::server::{
    PresentedToken, TokenRefusal, TokenRequestContext, append_challenge, request_uris,
};
use labby_primitives::product_credential::{
    BoundAccessGrant, ProductCredentialSelection, select_product_credential,
};

pub(in crate::api::router) fn auth_error_response_with_challenge(
    message: &str,
    metadata_url: &str,
    scopes: &[String],
) -> axum::response::Response {
    auth_error_response_for(message, metadata_url, scopes, TokenRefusal::Bearer)
}

/// As [`auth_error_response_with_challenge`], naming what was wrong with a token
/// that is tied to its client's key.
fn auth_error_response_for(
    message: &str,
    metadata_url: &str,
    scopes: &[String],
    refusal: TokenRefusal,
) -> axum::response::Response {
    let err = ToolError::Sdk {
        sdk_kind: "auth_failed".into(),
        message: message.into(),
    };
    let mut response = ApiError::new(err).into_response();
    let scope = scopes
        .iter()
        .map(String::as_str)
        .collect::<Vec<_>>()
        .join(" ");
    let metadata_url = quoted_challenge_value(metadata_url);
    let scope = quoted_challenge_value(&scope);
    let www_auth = format!("Bearer resource_metadata=\"{metadata_url}\", scope=\"{scope}\"");
    let value = HeaderValue::from_str(&www_auth)
        .expect("Bearer challenge serializer emits header-safe ASCII");
    response
        .headers_mut()
        .insert(header::WWW_AUTHENTICATE, value);
    append_challenge(response.headers_mut(), refusal);
    response
}

pub(in crate::api::router) fn quoted_challenge_value(value: &str) -> String {
    let mut encoded = String::with_capacity(value.len());
    for byte in value.bytes() {
        match byte {
            b'\\' => encoded.push_str("\\\\"),
            b'"' => encoded.push_str("\\\""),
            0x20..=0x7e => encoded.push(char::from(byte)),
            _ => encoded.push_str(&format!("%{byte:02X}")),
        }
    }
    encoded
}

pub(super) fn route_resource_metadata_url(
    route: &crate::config::ProtectedMcpRouteConfig,
) -> String {
    format!(
        "https://{}/.well-known/oauth-protected-resource{}",
        route.public_host,
        route.public_path.trim_end_matches('/')
    )
}

/// Give a caller of a gateway-subset route the gateway scopes that the default
/// scopes of a route stand for: `mcp:read` reads, `mcp:write` runs tools. Only
/// these routes do this; at Labby's main address the two scopes give nothing.
pub(super) fn add_gateway_scopes(request: &mut Request<Body>) {
    let Some(auth) = request
        .extensions_mut()
        .get_mut::<labby_auth::AuthContext>()
    else {
        return;
    };
    for (route_scope, gateway_scope) in [("mcp:read", "lab:read"), ("mcp:write", "lab")] {
        let has = |name: &str| auth.scopes.iter().any(|scope| scope == name);
        if has(route_scope) && !has(gateway_scope) {
            auth.scopes.push(gateway_scope.to_owned());
        }
    }
}

pub(super) struct AuthenticatedProtectedRoute {
    pub(super) identity: Option<labby_auth::VerifiedIdentity>,
    pub(super) transport: Option<crate::mcp::bound_access::TransportCredentialBinding>,
    pub(super) product_bound: Option<BoundAccessGrant>,
    /// The caller proved a Labby OAuth access token on a Project route.
    pub(super) project_oauth: bool,
}

pub(super) async fn authenticate_protected_route_request(
    request: &mut Request<Body>,
    route: &crate::config::ProtectedMcpRouteConfig,
    auth_state: Option<&labby_auth::state::AuthState>,
    product_adapter: Option<&crate::access::AccessCredentialAdapter>,
    actor_key_deriver: Option<&crate::observability::activity::ActorKeyDeriver>,
    static_token: Option<&str>,
    static_token_scopes: &[String],
) -> Result<AuthenticatedProtectedRoute, Box<axum::response::Response>> {
    let resource = route.public_resource();
    let Some(presented) = PresentedToken::from_headers(request.headers()) else {
        tracing::warn!(
            route = %route.name,
            resource = %resource,
            method = %crate::api::route_observability::loggable_client_value(request.method().as_str()),
            path = %crate::api::route_observability::loggable_request_path(request.uri().path()),
            "protected MCP route auth failed: missing bearer token"
        );
        return Err(auth_error_response_with_challenge(
            "missing bearer token",
            &route_resource_metadata_url(route),
            &route.scopes,
        )
        .into());
    };
    // Only an OAuth access token can be tied to a client's key.
    let credential = if presented.with_proof {
        ProductCredentialSelection::NotProductCredential
    } else {
        select_product_credential(&presented.token)
    };
    match credential {
        ProductCredentialSelection::Malformed(_) => {
            return Err(auth_error_response_with_challenge(
                "invalid bearer token",
                &route_resource_metadata_url(route),
                &route.scopes,
            )
            .into());
        }
        ProductCredentialSelection::Parsed(credential) => {
            let Some(adapter) = product_adapter else {
                return Err(auth_error_response_with_challenge(
                    "invalid bearer token",
                    &route_resource_metadata_url(route),
                    &route.scopes,
                )
                .into());
            };
            let effective_target = route.effective_target();
            let (project_id, loadout_id) = match &effective_target {
                ProtectedMcpRouteEffectiveTarget::GatewaySubset(target) => {
                    (target.project_id.as_deref(), target.loadout.as_deref())
                }
                _ => {
                    return Err(auth_error_response_with_challenge(
                        "invalid bearer token",
                        &route_resource_metadata_url(route),
                        &route.scopes,
                    )
                    .into());
                }
            };
            let verified = adapter
                .bind_protected_route(
                    &credential,
                    crate::access::ProtectedCredentialRequirements {
                        route_id: &route.name,
                        resource: &resource,
                        project_id,
                        loadout_id,
                        scopes: &route.scopes,
                    },
                )
                .await
                .map_err(|_| {
                    auth_error_response_with_challenge(
                        "invalid bearer token",
                        &route_resource_metadata_url(route),
                        &route.scopes,
                    )
                })?;
            let source = verified.source;
            let bound = verified.bound;
            let identity = labby_auth::VerifiedIdentity::local_credential_with_issuer(
                labby_auth::Authenticator::ProductCredential,
                bound.issuer.clone(),
                bound.credential_id.clone(),
            )
            .map_err(|_| {
                auth_error_response_with_challenge(
                    "invalid authenticated identity",
                    &route_resource_metadata_url(route),
                    &route.scopes,
                )
            })?;
            let auth = labby_auth::AuthContext {
                actor_key: derive_actor_key(actor_key_deriver, &bound.principal_id),
                sub: bound.principal_id.clone(),
                scopes: bound.scopes.clone(),
                issuer: bound.issuer.clone(),
                via_session: false,
                csrf_token: None,
                email: None,
            };
            let transport = crate::mcp::bound_access::validated_product_transport_binding(
                &bound.issuer,
                &bound.credential_id,
                bound.credential_generation,
                bound.expires_at,
                std::time::SystemTime::now(),
            )
            .map_err(|_| {
                auth_error_response_with_challenge(
                    "invalid bearer token",
                    &route_resource_metadata_url(route),
                    &route.scopes,
                )
            })?;
            request.extensions_mut().insert(identity.clone());
            request.extensions_mut().insert(source);
            request.extensions_mut().insert(bound.clone());
            request.extensions_mut().insert(auth);
            return Ok(AuthenticatedProtectedRoute {
                identity: Some(identity),
                transport: Some(transport),
                product_bound: Some(bound),
                project_oauth: false,
            });
        }
        ProductCredentialSelection::NotProductCredential => {}
    }
    let requires_project_binding = matches!(
        route.effective_target(),
        ProtectedMcpRouteEffectiveTarget::GatewaySubset(target)
            if target.project_id.is_some()
    );
    // The static bearer authenticates a project-less route the same way it does
    // root /mcp, under the same OAuth policy switch; Project routes need a user.
    let static_token_blocked = auth_state.is_some_and(|state| {
        state.config.disable_static_token_with_oauth
            && matches!(state.config.mode, labby_auth::config::AuthMode::OAuth)
    });
    // Like the OAuth path below: the key's scopes must cover the route's, or include lab:admin.
    let static_scopes_cover_route = static_token_scopes.iter().any(|s| s == "lab:admin")
        || route
            .scopes
            .iter()
            .all(|required| static_token_scopes.iter().any(|s| s == required));
    if !requires_project_binding
        && !static_token_blocked
        && !presented.with_proof
        && static_scopes_cover_route
        && let Some(expected) = static_token
        && labby_auth::tokens_equal(&presented.token, expected)
    {
        let sub = "static-bearer".to_string();
        let identity = labby_auth::VerifiedIdentity::local_credential(
            labby_auth::Authenticator::StaticBearer,
            "static-bearer:primary",
        )
        .expect("the configured static bearer slot has a stable non-empty identity");
        request.extensions_mut().insert(identity);
        request.extensions_mut().insert(labby_auth::AuthContext {
            actor_key: derive_actor_key(actor_key_deriver, &sub),
            sub,
            scopes: static_token_scopes.to_vec(),
            issuer: "local".to_string(),
            via_session: false,
            csrf_token: None,
            email: None,
        });
        return Ok(AuthenticatedProtectedRoute {
            identity: None,
            transport: None,
            product_bound: None,
            project_oauth: false,
        });
    }
    let Some(auth_state) = auth_state else {
        tracing::error!(
            route = %route.name,
            resource = %resource,
            "protected MCP route auth failed: oauth auth state missing"
        );
        return Err(auth_error_response_with_challenge(
            "oauth auth state is not configured",
            &route_resource_metadata_url(route),
            &route.scopes,
        )
        .into());
    };
    let Some(expected_issuer) = auth_state
        .config
        .public_url
        .as_ref()
        .map(|url| url.as_str().trim_end_matches('/').to_string())
    else {
        tracing::error!(
            route = %route.name,
            resource = %resource,
            "protected MCP route auth failed: LABBY_PUBLIC_URL missing"
        );
        return Err(auth_error_response_with_challenge(
            "server misconfigured: LABBY_PUBLIC_URL required for JWT validation",
            &route_resource_metadata_url(route),
            &route.scopes,
        )
        .into());
    };
    let uris = request_uris(&resource, &expected_issuer, request.uri().path());
    let claims = auth_state
        .validate_request_token(
            &presented,
            &TokenRequestContext {
                headers: request.headers(),
                method: request.method(),
                uris: &uris,
                proof_checked: false,
            },
            &resource,
            &expected_issuer,
        )
        .map_err(|refusal| {
            tracing::warn!(
                ?refusal,
                route = %route.name,
                resource = %resource,
                method = %crate::api::route_observability::loggable_client_value(request.method().as_str()),
                path = %crate::api::route_observability::loggable_request_path(request.uri().path()),
                "protected MCP route auth failed: JWT validation failed"
            );
            auth_error_response_for(
                "invalid bearer token",
                &route_resource_metadata_url(route),
                &route.scopes,
                refusal,
            )
        })?;
    if !auth_state.admits_access_token(&claims) {
        tracing::warn!(
            route = %route.name,
            resource = %resource,
            "protected MCP route auth failed: access token was revoked"
        );
        return Err(auth_error_response_with_challenge(
            "invalid bearer token",
            &route_resource_metadata_url(route),
            &route.scopes,
        )
        .into());
    }
    let required_scopes = route.scopes.iter().map(String::as_str).collect::<Vec<_>>();
    let granted = claims.scope.split_whitespace().collect::<Vec<_>>();
    let is_lab_admin = granted.iter().any(|s| *s == "lab:admin");
    if !is_lab_admin
        && !required_scopes
            .iter()
            .all(|required| granted.iter().any(|scope| scope == required))
    {
        tracing::warn!(
            route = %route.name,
            resource = %resource,
            subject_id = %labby_auth::util::fingerprint(&claims.sub),
            required_scopes = ?required_scopes,
            granted_scopes = ?granted,
            "protected MCP route auth failed: insufficient scope"
        );
        let mut response = ApiError::new(ToolError::Sdk {
            sdk_kind: "forbidden".into(),
            message: "insufficient OAuth scope for protected MCP route".into(),
        })
        .into_response();
        let scope = required_scopes.join(" ");
        let scope = quoted_challenge_value(&scope);
        let metadata_url = quoted_challenge_value(&route_resource_metadata_url(route));
        let challenge = format!(
            "Bearer error=\"insufficient_scope\", scope=\"{scope}\", resource_metadata=\"{}\"",
            metadata_url
        );
        let value = HeaderValue::from_str(&challenge)
            .expect("Bearer challenge serializer emits header-safe ASCII");
        response
            .headers_mut()
            .insert(header::WWW_AUTHENTICATE, value);
        append_challenge(response.headers_mut(), TokenRefusal::Bearer);
        return Err(response.into());
    }
    let subject_id = labby_auth::util::fingerprint(&claims.sub);
    let issuer = claims.iss.clone();
    let granted_scopes = granted.iter().map(|scope| (*scope).to_string()).collect();
    request
        .extensions_mut()
        .insert(labby_auth::auth_context::AuthorizedClientId(
            std::sync::Arc::from(claims.azp.as_str()),
        ));
    request
        .extensions_mut()
        .insert(crate::api::oauth::AuthContext {
            actor_key: derive_actor_key(actor_key_deriver, &claims.sub),
            sub: claims.sub.clone(),
            scopes: granted_scopes,
            issuer: claims.iss.clone(),
            via_session: false,
            csrf_token: None,
            email: None,
        });
    tracing::info!(
        route = %route.name,
        resource = %resource,
        subject_id = %subject_id,
        issuer = %issuer,
        granted_scopes = ?granted,
        "protected MCP route bearer and scope validation accepted"
    );
    let identity = requires_project_binding
        .then(|| labby_auth::verified_identity_from_access_claims(&claims, &auth_state.config))
        .transpose()
        .map_err(|_| {
            auth_error_response_with_challenge(
                "invalid authenticated identity",
                &route_resource_metadata_url(route),
                &route.scopes,
            )
        })?;
    let transport = requires_project_binding
        .then(|| {
            crate::mcp::bound_access::validate_transport_credential_binding(
                &claims.iss,
                &claims.jti,
                claims.exp,
                std::time::SystemTime::now(),
            )
        })
        .transpose()
        .map_err(|_| {
            auth_error_response_with_challenge(
                "invalid bearer token",
                &route_resource_metadata_url(route),
                &route.scopes,
            )
        })?;
    Ok(AuthenticatedProtectedRoute {
        identity,
        transport,
        product_bound: None,
        project_oauth: requires_project_binding,
    })
}

#[cfg(all(test, feature = "gateway"))]
mod tests {
    use super::*;
    use crate::dispatch::agent_host::mcp_tokens::AgentMcpTokens;
    use labby_agent_host::mcp_token::McpTokens as _;
    use labby_agent_host::{OwnerId, SessionId};

    /// A route at Labby's own MCP address shares its audience, so an agent
    /// token passes signature and scope checks there after it was revoked.
    #[tokio::test]
    async fn a_route_at_labbys_mcp_address_refuses_a_revoked_agent_token() {
        let directory = crate::access::test_support::secure_tempdir();
        let auth = std::sync::Arc::new(
            labby_auth::state::AuthState::new(labby_auth::config::AuthConfig {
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
                    labby_auth::at_rest::TokenEncryptionKey::from_encoded(&"11".repeat(32))
                        .unwrap(),
                ),
                ..Default::default()
            })
            .await
            .unwrap(),
        );
        let route: crate::config::ProtectedMcpRouteConfig =
            serde_json::from_value(serde_json::json!({
                "name": "root", "enabled": true, "public_host": "lab.example.com",
                "public_path": "/mcp", "scopes": ["lab:read"],
                "target": {"kind": "gateway_subset", "upstreams": ["one"]},
            }))
            .unwrap();
        let tokens = AgentMcpTokens::install(std::sync::Arc::clone(&auth));
        let owner = OwnerId::new("owner");
        let session = SessionId::new("s1");
        tokens.connected(&owner, "owner", true, &["lab:read".into()]);
        let endpoint = tokens.issue(&owner, &session, false).unwrap();
        let authenticate = || async {
            let mut request = Request::builder()
                .header(
                    header::AUTHORIZATION,
                    format!("Bearer {}", endpoint.bearer.expose()),
                )
                .body(Body::empty())
                .unwrap();
            authenticate_protected_route_request(
                &mut request,
                &route,
                Some(&auth),
                None,
                None,
                None,
                &[],
            )
            .await
            .map(|_| ())
            .map_err(|response| response.status())
        };

        assert_eq!(authenticate().await, Ok(()));
        tokens.revoke(&session);
        assert_eq!(
            authenticate().await,
            Err(axum::http::StatusCode::UNAUTHORIZED)
        );
    }
}

#[cfg(all(test, feature = "gateway"))]
#[path = "auth_dpop_tests.rs"]
mod dpop_tests;

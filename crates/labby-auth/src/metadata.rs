use axum::{Json, extract::State};

use crate::state::AuthState;
use crate::types::{AuthorizationServerMetadata, ProtectedResourceMetadata};

fn route_path(state: &AuthState, id: crate::routes::AuthRouteId) -> &'static str {
    crate::routes::auth_route_specs(state.inbound_provider.kind())
        .into_iter()
        .find(|spec| spec.id == id)
        .expect("canonical OAuth route is present")
        .path
}

pub async fn authorization_server_metadata(
    State(state): State<AuthState>,
) -> Json<AuthorizationServerMetadata> {
    let base = public_base_url(&state);
    let has_machine_clients = !state.config.machine_clients.is_empty();
    let has_enterprise_issuers = !state.config.enterprise_issuers.is_empty();
    let mut grant_types_supported = vec![
        "authorization_code".to_string(),
        "refresh_token".to_string(),
    ];
    if has_machine_clients {
        grant_types_supported.push("client_credentials".to_string());
    }
    if has_enterprise_issuers {
        grant_types_supported.push("urn:ietf:params:oauth:grant-type:jwt-bearer".to_string());
    }
    // `private_key_jwt` is unconditional: any CIMD client may declare it in its
    // metadata document, and `/token` honours that declaration whether or not
    // preregistered machine clients exist. Only `client_secret_basic` depends
    // on machine clients.
    let mut token_auth_methods = vec!["none".to_string(), "private_key_jwt".to_string()];
    if has_machine_clients {
        token_auth_methods.push("client_secret_basic".to_string());
    }
    Json(AuthorizationServerMetadata {
        issuer: authorization_server_issuer(&state),
        authorization_endpoint: format!(
            "{base}{}",
            route_path(&state, crate::routes::AuthRouteId::Authorize)
        ),
        token_endpoint: token_endpoint(&state),
        revocation_endpoint: format!(
            "{base}{}",
            route_path(&state, crate::routes::AuthRouteId::Revoke)
        ),
        registration_endpoint: state.config.enable_dynamic_registration.then(|| {
            format!(
                "{base}{}",
                route_path(&state, crate::routes::AuthRouteId::Register)
            )
        }),
        native_callback_endpoint: Some(native_callback_endpoint(&state)),
        // Keep the legacy field absent so pre-v2 Palette releases safely fall
        // back to loopback rather than polling caller-controlled `state`.
        native_poll_endpoint: None,
        native_poll_endpoint_v2: Some(native_poll_endpoint(&state)),
        native_authorization_start_media_type: Some(
            "application/vnd.labby.native-oauth-start+json".to_string(),
        ),
        jwks_uri: format!(
            "{base}{}",
            route_path(&state, crate::routes::AuthRouteId::Jwks)
        ),
        response_types_supported: vec!["code".to_string()],
        scopes_supported: state.config.scopes_supported.clone(),
        grant_types_supported,
        code_challenge_methods_supported: vec!["S256".to_string()],
        token_endpoint_auth_methods_supported: token_auth_methods,
        // RFC 8414 requires this whenever `private_key_jwt` is advertised, and
        // it now always is. The list mirrors `ensure_allowed_algorithm` in
        // `token.rs`.
        token_endpoint_auth_signing_alg_values_supported: vec![
            "EdDSA".to_string(),
            "RS256".to_string(),
            "ES256".to_string(),
        ],
        dpop_signing_alg_values_supported: crate::dpop::advertised_algorithms(),
        // Codex 0.144.3 drops `iss` from its local callback before handing the
        // response to rmcp (openai/codex#34684). Operators may explicitly
        // disable RFC 9207 response-issuer binding until that client defect is
        // fixed; standards-compliant metadata remains the default.
        authorization_response_iss_parameter_supported: !state.config.codex_issuer_compatibility,
        client_id_metadata_document_supported: true,
        sign_in_provider: state.inbound_provider.kind(),
        authorization_grant_profiles_supported: if has_enterprise_issuers {
            vec!["urn:ietf:params:oauth:grant-profile:id-jag".to_string()]
        } else {
            Vec::new()
        },
    })
}

pub async fn protected_resource_metadata(
    State(state): State<AuthState>,
) -> Json<ProtectedResourceMetadata> {
    let scopes_supported = state
        .config
        .scopes_supported
        .iter()
        .filter(|scope| scope.as_str() != "offline_access")
        .cloned()
        .collect();
    Json(ProtectedResourceMetadata {
        resource: canonical_resource_url(&state),
        authorization_servers: vec![authorization_server_issuer(&state)],
        scopes_supported,
        bearer_methods_supported: vec!["header".to_string()],
        dpop_signing_alg_values_supported: crate::dpop::advertised_algorithms(),
    })
}

pub async fn jwks(State(state): State<AuthState>) -> Json<crate::jwt::JwksDocument> {
    Json(state.signing_keys.jwks().clone())
}

/// The exact authorization-server issuer identifier.
///
/// Authorization-server metadata publishes it as `issuer`, authorization
/// responses return it as `iss`, and every protected resource metadata
/// document must list it in `authorization_servers`. Clients compare these by
/// exact string, so every publisher must call this helper rather than derive
/// the value from `public_url` itself.
#[must_use]
pub fn authorization_server_issuer(state: &AuthState) -> String {
    public_base_url(state)
}

/// The address clients send token requests to, and name in their proofs.
pub(crate) fn token_endpoint(state: &AuthState) -> String {
    format!(
        "{}{}",
        public_base_url(state),
        route_path(state, crate::routes::AuthRouteId::Token)
    )
}

pub(crate) fn public_base_url(state: &AuthState) -> String {
    // Panicking on absent public_url is intentional: this is a programmer/operator
    // error (misconfigured server). Callers are not expected to handle a missing URL.
    #[allow(clippy::expect_used)]
    state
        .config
        .public_url
        .as_ref()
        .expect("oauth state must have public_url configured")
        .as_str()
        .trim_end_matches('/')
        .to_string()
}

pub(crate) fn native_callback_endpoint(state: &AuthState) -> String {
    format!("{}/native/callback", public_base_url(state))
}

pub(crate) fn native_poll_endpoint(state: &AuthState) -> String {
    format!("{}/native/poll", public_base_url(state))
}

pub fn canonical_resource_url(state: &AuthState) -> String {
    let base = public_base_url(state);
    let suffix = state.config.resource_path.trim_start_matches('/');
    if suffix.is_empty() {
        base
    } else {
        format!("{base}/{suffix}")
    }
}

#[cfg(test)]
mod tests;

// HTTP auth middleware intentionally returns complete Axum responses on denial,
// which keeps the rejection contract centralized at the cost of a larger Err.
#![allow(clippy::result_large_err)]

//! Authentication, authorization, OAuth, session, and token support for Labby services.

#[cfg(all(test, feature = "http-axum"))]
mod admin_scope_tests;
pub mod at_rest;
#[cfg(feature = "http-axum")]
pub mod auth_context;
#[cfg(feature = "http-axum")]
pub mod authelia;
#[cfg(feature = "http-axum")]
pub mod authorize;
#[cfg(all(test, feature = "http-axum"))]
mod authorize_limits_tests;
pub mod browser_authority;
#[cfg(test)]
mod browser_authority_tests;
#[cfg(feature = "callback-relay")]
pub mod callback_relay;
#[cfg(feature = "http-axum")]
pub mod cimd;
pub mod config;
mod config_providers;
pub mod dpop;
pub mod error;
pub mod google;
#[cfg(any(test, feature = "http-axum", feature = "upstream-oauth-rmcp"))]
mod google_refresh;
pub mod jwt;
mod linear;
#[cfg(feature = "http-axum")]
pub use linear::LinearProvider;
#[cfg(all(feature = "http-axum", feature = "upstream-oauth-rmcp"))]
pub(crate) mod linear_mcp;
#[cfg(feature = "http-axum")]
pub mod metadata;
#[cfg(feature = "http-axum")]
pub mod middleware;
pub mod oauth_provider;
#[cfg(feature = "http-axum")]
mod oidc;
#[cfg(feature = "http-axum")]
pub mod oidc_login;
#[cfg(all(test, feature = "http-axum"))]
mod oidc_login_tests;
pub mod project_session;
#[cfg(feature = "http-axum")]
mod provider_http;
#[cfg(feature = "http-axum")]
mod remote;
pub mod resource_registry;
#[cfg(feature = "http-axum")]
pub mod routes;
#[cfg(feature = "http-axum")]
pub mod session;
#[cfg(feature = "http-axum")]
mod setup_handoff;
#[cfg(all(test, feature = "http-axum"))]
mod sign_in_admission_tests;
pub mod sqlite;
pub mod state;
#[cfg(feature = "http-axum")]
pub mod static_session;
#[cfg(feature = "http-axum")]
pub mod token;
pub mod trusted_host;
pub mod types;
#[cfg(feature = "upstream-oauth-rmcp")]
pub mod upstream;
pub mod util;
mod verified_identity;
#[cfg(all(test, feature = "http-axum"))]
mod viewer_domain_tests;
#[cfg(feature = "http-axum")]
pub mod visitor;

pub use verified_identity::{
    Authenticator, PrincipalLink, VerifiedIdentity, VerifiedIdentityError, static_bearer_identity,
    verified_browser_session_identity, verified_identity_from_access_claims,
};

#[cfg(feature = "http-axum")]
pub use auth_context::{AuthContext, auth_context, www_authenticate_value};
#[cfg(feature = "http-axum")]
pub use middleware::{
    ActorKeyDeriver, AuthLayer, AuthService, ProductAccessGrantResolutionFuture,
    ProductAccessGrantResolver, ProjectSessionRevalidationError, ProjectSessionRevalidationFuture,
    ProjectSessionRevalidator, RequiredScopes, browser_session_scopes, is_configured_admin_email,
    parse_bearer_token, tokens_equal,
};
pub use types::AllowedUserRole;
pub use types::ProjectSessionBinding;

#[cfg(test)]
pub mod test_support;

#[cfg(feature = "http-axum")]
pub mod pages;

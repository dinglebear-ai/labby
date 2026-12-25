//! Auth context injected into request extensions by [`crate::middleware::AuthLayer`].
//!
//! Downstream handlers can read this when they need caller identity or scope
//! checks, but not every route consumes it yet.

use axum::http::request::Parts;
use std::sync::Arc;

/// Cryptographically verified OAuth client identity from a signed access-token
/// `azp` claim. This extension is deliberately separate from `AuthContext` so
/// non-OAuth authentication paths cannot accidentally claim a verified client.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuthorizedClientId(pub Arc<str>);

/// Stored in request extensions by the HTTP auth middleware (see
/// [`crate::middleware::AuthLayer`]).
#[derive(Debug, Clone)]
pub struct AuthContext {
    /// JWT `sub` claim (or `"static-bearer"` for static-token requests).
    pub sub: String,
    /// Optional opaque actor key (lab-specific observability hook); produced
    /// by the [`crate::middleware::ActorKeyDeriver`] closure when one is
    /// installed on the layer. Consumers without an actor-key concept
    /// (syslog-mcp etc.) leave this `None`.
    pub actor_key: Option<Arc<str>>,
    /// Effective scopes for this request.
    pub scopes: Vec<String>,
    /// JWT `iss` claim (or `"local"` / `"browser-session"` sentinel).
    pub issuer: String,
    /// `true` when the request was authenticated via the browser session
    /// cookie rather than a bearer token.
    pub via_session: bool,
    /// Browser-session CSRF token, when the request was authenticated via
    /// session cookie. Echoed back to handlers that need to mint a fresh
    /// `x-csrf-token` for follow-up state-changing requests.
    pub csrf_token: Option<String>,
    /// Verified Google email tied to the browser session, when known.
    pub email: Option<String>,
}

/// Build the value of an `WWW-Authenticate: Bearer ...` response header
/// pointing browsers/agents at the protected-resource metadata document.
#[must_use]
pub fn www_authenticate_value(resource_url: &str) -> String {
    format!(
        "Bearer resource_metadata=\"{}\"",
        protected_resource_metadata_url(resource_url)
    )
}

/// Build the RFC 9728 metadata endpoint from the resource's authorization
/// origin. Resource paths, queries, and fragments are deliberately excluded:
/// Labby's metadata route is mounted at the origin root.
#[must_use]
pub fn protected_resource_metadata_url(resource_url: &str) -> String {
    let Ok(mut url) = url::Url::parse(resource_url) else {
        return format!(
            "{}/.well-known/oauth-protected-resource",
            resource_url.trim_end_matches('/')
        );
    };
    url.set_path("/.well-known/oauth-protected-resource");
    url.set_query(None);
    url.set_fragment(None);
    url.to_string()
}

/// Convenience accessor for handlers that have already split a request into
/// [`Parts`].
#[must_use]
pub fn auth_context(parts: &Parts) -> Option<&AuthContext> {
    parts.extensions.get::<AuthContext>()
}

#[cfg(test)]
mod tests {
    use super::{protected_resource_metadata_url, www_authenticate_value};

    #[test]
    fn www_authenticate_value_appends_metadata_path_and_strips_trailing_slash() {
        assert_eq!(
            www_authenticate_value("https://lab.example.com/"),
            "Bearer resource_metadata=\"https://lab.example.com/.well-known/oauth-protected-resource\""
        );
        assert_eq!(
            www_authenticate_value("https://lab.example.com"),
            "Bearer resource_metadata=\"https://lab.example.com/.well-known/oauth-protected-resource\""
        );
    }

    #[test]
    fn metadata_url_uses_origin_and_preserves_scheme_host_and_port() {
        assert_eq!(
            protected_resource_metadata_url(
                "https://proxy.example:53147/mcp/nested?code=secret#fragment"
            ),
            "https://proxy.example:53147/.well-known/oauth-protected-resource"
        );
        assert_eq!(
            www_authenticate_value("http://127.0.0.1:8765/prefix/mcp"),
            "Bearer resource_metadata=\"http://127.0.0.1:8765/.well-known/oauth-protected-resource\""
        );
    }
}

/// Server-created consent evidence for a bounded background subscription.
/// Contains no access or refresh token. It can only be minted from claims
/// already verified by the HTTP authentication layer.
#[derive(Clone)]
pub struct VerifiedOAuthGrant {
    state: Arc<crate::state::AuthState>,
    client: String,
    subject: String,
    resource: String,
    scope: String,
    provider: crate::types::ProviderBinding,
    family: Arc<tokio::sync::OnceCell<Option<String>>>,
}

impl VerifiedOAuthGrant {
    pub(crate) fn from_claims(
        state: &Arc<crate::state::AuthState>,
        claims: &crate::jwt::AccessClaims,
    ) -> Option<Self> {
        let provider = state.inbound_provider_binding();
        if claims.identity_issuer.as_deref() != Some(provider.identity_issuer.as_str()) {
            return None;
        }
        Some(Self {
            state: Arc::clone(state),
            client: claims.azp.clone(),
            subject: claims.sub.clone(),
            resource: claims.aud.clone(),
            scope: claims.scope.clone(),
            provider,
            // A client can have several grants for the same person, one for
            // each machine. An older token does not say which is its own.
            family: Arc::new(tokio::sync::OnceCell::new_with(
                claims.grant_family.clone().map(Some),
            )),
        })
    }

    /// Recheck the grant, including provider replacement and consent
    /// revocation, on the same authority tuple that enrolled the subscription.
    pub async fn is_current(&self) -> Result<bool, crate::error::AuthError> {
        let lookup = |family| {
            self.state.store.current_oauth_grant_family(
                self.client.clone(),
                self.subject.clone(),
                self.resource.clone(),
                self.scope.clone(),
                self.provider.clone(),
                family,
            )
        };
        if let Some(family) = self.family.get() {
            return match family {
                Some(family) => Ok(lookup(Some(family.clone())).await?.is_some()),
                None => Ok(false),
            };
        }
        // Normal rotation preserves the grant that authorized enrollment.
        // A new consent receives a different grant, even for the same tuple.
        Ok(self
            .family
            .get_or_try_init(|| lookup(None))
            .await?
            .is_some())
    }

    /// Whether today's policy would still renew the grant: the person is
    /// admitted, not suspended, and may have its scopes.
    pub async fn is_allowed(&self) -> Result<bool, crate::error::AuthError> {
        let email = self
            .state
            .store
            .current_verified_inbound_email(&self.provider.identity_issuer, &self.subject)
            .await?;
        let Some(email) = email else {
            // Google renews from its own credential, without this record.
            let kind = self.state.inbound_provider.kind();
            return Ok(!kind.keeps_verified_identity());
        };
        crate::authorize::may_renew(&self.state, &self.subject, &email, &self.scope).await
    }
}

//! Verified authentication facts used to link transport credentials to Principals.

use std::collections::HashSet;

use thiserror::Error;

use crate::util::fingerprint;

const INITIAL_GENERATION: u64 = 1;

/// Authentication mechanism that produced a verified identity fact.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Authenticator {
    /// Authenticated by a server-side browser session.
    BrowserSession,
    /// Authenticated by a Labby-issued OAuth bearer token.
    OauthBearer,
    /// Authenticated by a configured static bearer credential.
    StaticBearer,
    /// Authenticated by a verified, project-bound product credential.
    ProductCredential,
    /// Authenticated by kernel-provided Unix peer credentials.
    UnixPeer,
}

impl Authenticator {
    const fn default_transport_issuer(self) -> &'static str {
        match self {
            Self::BrowserSession => "browser-session",
            Self::OauthBearer => "labby-jwt",
            Self::StaticBearer => "local",
            Self::ProductCredential => "product-credential",
            Self::UnixPeer => "unix-peer",
        }
    }
}

/// A canonical provider issuer admitted by the authentication boundary.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct TrustedIssuer(String);

/// Exact allowlist of canonical external identity-provider issuers.
#[derive(Clone, Debug, PartialEq, Eq)]
struct TrustedIssuerRegistry {
    issuers: HashSet<String>,
}

impl TrustedIssuerRegistry {
    /// Construct an issuer allowlist, rejecting unsafe or ambiguous issuer URLs.
    fn new<I, S>(issuers: I) -> Result<Self, VerifiedIdentityError>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        let issuers = issuers
            .into_iter()
            .map(|issuer| canonicalize_issuer(issuer.as_ref()))
            .collect::<Result<HashSet<_>, _>>()?;
        if issuers.is_empty() {
            return Err(VerifiedIdentityError::EmptyIssuerRegistry);
        }
        Ok(Self { issuers })
    }

    /// Resolve an asserted issuer to its canonical, explicitly trusted value.
    fn resolve(&self, issuer: &str) -> Result<TrustedIssuer, VerifiedIdentityError> {
        let issuer = canonicalize_issuer(issuer)?;
        if !self.issuers.contains(&issuer) {
            return Err(VerifiedIdentityError::UntrustedIssuer);
        }
        Ok(TrustedIssuer(issuer))
    }

    fn google() -> Self {
        Self::new([crate::google::GOOGLE_ISSUER]).expect("the built-in Google issuer is valid")
    }
}

/// Stable identity key used by the access-control layer to link a Principal.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum PrincipalLink {
    /// Identity asserted by a trusted external provider.
    External {
        /// Canonical provider issuer.
        issuer: String,
        /// Stable provider subject.
        subject: String,
    },
    /// Identity asserted by a stable local credential identifier.
    LocalCredential {
        /// Stable identifier assigned by the authentication boundary.
        credential_id: String,
    },
}

impl PrincipalLink {
    /// Stable redacted identifier for this already-validated durable link.
    ///
    /// This performs no issuer admission. It is suitable for checking a link
    /// that was validated before persistence without coupling reads to the
    /// process's current provider configuration.
    #[must_use]
    pub fn safe_fingerprint(&self) -> String {
        let material = match self {
            Self::External { issuer, subject } => format!("external\0{issuer}\0{subject}"),
            Self::LocalCredential { credential_id } => format!("local\0{credential_id}"),
        };
        fingerprint(&material)
    }
}

/// Verified identity plus the authentication facts that produced its link.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VerifiedIdentity {
    authenticator: Authenticator,
    transport_credential_issuer: String,
    principal_link: PrincipalLink,
}

impl VerifiedIdentity {
    /// Version of the boundary verification facts represented by this type.
    pub const VERIFICATION_SCHEMA_VERSION: u64 = INITIAL_GENERATION;
    /// Version of the durable Principal-link encoding represented by this type.
    pub const LINK_SCHEMA_VERSION: u64 = INITIAL_GENERATION;

    /// Construct a verified identity for the built-in trusted provider.
    pub fn external(
        authenticator: Authenticator,
        issuer: impl AsRef<str>,
        subject: impl Into<String>,
    ) -> Result<Self, VerifiedIdentityError> {
        let transport_issuer = authenticator.default_transport_issuer();
        Self::external_with_transport_issuer(authenticator, transport_issuer, issuer, subject)
    }

    /// Construct a verified built-in-provider identity with its actual transport issuer.
    pub(crate) fn external_with_transport_issuer(
        authenticator: Authenticator,
        transport_credential_issuer: impl Into<String>,
        issuer: impl AsRef<str>,
        subject: impl Into<String>,
    ) -> Result<Self, VerifiedIdentityError> {
        let issuer = TrustedIssuerRegistry::google().resolve(issuer.as_ref())?;
        Self::external_with_facts(authenticator, transport_credential_issuer, issuer, subject)
    }

    /// Construct an external identity from the configured provider allowlist.
    pub(crate) fn external_from_allowed_issuers<I, S>(
        authenticator: Authenticator,
        transport_credential_issuer: impl Into<String>,
        issuer: impl AsRef<str>,
        subject: impl Into<String>,
        allowed_issuers: I,
    ) -> Result<Self, VerifiedIdentityError>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        let issuer = TrustedIssuerRegistry::new(allowed_issuers)?.resolve(issuer.as_ref())?;
        Self::external_with_facts(authenticator, transport_credential_issuer, issuer, subject)
    }

    /// Construct a verified external identity from boundary-validated facts.
    fn external_with_facts(
        authenticator: Authenticator,
        transport_credential_issuer: impl Into<String>,
        issuer: TrustedIssuer,
        subject: impl Into<String>,
    ) -> Result<Self, VerifiedIdentityError> {
        let subject = subject.into();
        if subject.trim().is_empty() {
            return Err(VerifiedIdentityError::EmptySubject);
        }
        Self::from_link(
            authenticator,
            transport_credential_issuer,
            PrincipalLink::External {
                issuer: issuer.0,
                subject,
            },
        )
    }

    /// Construct a verified local/service credential identity.
    pub fn local_credential(
        authenticator: Authenticator,
        credential_id: impl Into<String>,
    ) -> Result<Self, VerifiedIdentityError> {
        let transport_issuer = authenticator.default_transport_issuer();
        Self::local_credential_with_issuer(authenticator, transport_issuer, credential_id)
    }

    /// Construct a local identity with its actual transport credential issuer.
    pub fn local_credential_with_issuer(
        authenticator: Authenticator,
        transport_credential_issuer: impl Into<String>,
        credential_id: impl Into<String>,
    ) -> Result<Self, VerifiedIdentityError> {
        let credential_id = credential_id.into();
        if credential_id.trim().is_empty() {
            return Err(VerifiedIdentityError::EmptyCredentialId);
        }
        Self::from_link(
            authenticator,
            transport_credential_issuer,
            PrincipalLink::LocalCredential { credential_id },
        )
    }

    /// Rehydrate a previously authorized durable delegation from a trusted local store.
    ///
    /// This does not authenticate a request and must never consume caller-supplied
    /// identity JSON. The caller must resolve the exact link against its current
    /// active principal, organization and role policy before every admission.
    /// Delegations outlive a bearer/session expiry, but not link or policy revocation.
    /// Public only for the sibling product crate; this internal workspace crate is unpublished.
    #[doc(hidden)]
    pub fn for_durable_delegation(
        authenticator: Authenticator,
        transport_credential_issuer: impl Into<String>,
        principal_link: PrincipalLink,
    ) -> Result<Self, VerifiedIdentityError> {
        match &principal_link {
            PrincipalLink::External { issuer, subject } => {
                let canonical = canonicalize_issuer(issuer)?;
                if canonical != *issuer {
                    return Err(VerifiedIdentityError::UntrustedIssuer);
                }
                if subject.trim().is_empty() {
                    return Err(VerifiedIdentityError::EmptySubject);
                }
            }
            PrincipalLink::LocalCredential { credential_id } => {
                if credential_id.trim().is_empty() {
                    return Err(VerifiedIdentityError::EmptyCredentialId);
                }
            }
        }
        Self::from_link(authenticator, transport_credential_issuer, principal_link)
    }

    fn from_link(
        authenticator: Authenticator,
        transport_credential_issuer: impl Into<String>,
        principal_link: PrincipalLink,
    ) -> Result<Self, VerifiedIdentityError> {
        let transport_credential_issuer = transport_credential_issuer.into();
        if transport_credential_issuer.trim().is_empty() {
            return Err(VerifiedIdentityError::EmptyTransportIssuer);
        }
        Ok(Self {
            authenticator,
            transport_credential_issuer,
            principal_link,
        })
    }

    /// Authentication mechanism used for this request.
    #[must_use]
    pub const fn authenticator(&self) -> Authenticator {
        self.authenticator
    }

    /// Issuer of the presented transport credential, not the identity provider.
    #[must_use]
    pub fn transport_credential_issuer(&self) -> &str {
        &self.transport_credential_issuer
    }

    /// Stable Principal-link key, independent of authentication mechanism.
    #[must_use]
    pub const fn principal_link(&self) -> &PrincipalLink {
        &self.principal_link
    }

    /// Stable redacted identifier suitable for logs and audit correlation.
    #[must_use]
    pub fn safe_fingerprint(&self) -> String {
        self.principal_link.safe_fingerprint()
    }

    /// Redacted fingerprint of the complete verified transport binding.
    #[must_use]
    pub fn safe_binding_fingerprint(&self) -> String {
        let authenticator = match self.authenticator {
            Authenticator::BrowserSession => "browser_session",
            Authenticator::OauthBearer => "oauth_bearer",
            Authenticator::StaticBearer => "static_bearer",
            Authenticator::ProductCredential => "product_credential",
            Authenticator::UnixPeer => "unix_peer",
        };
        let principal = self.principal_link.safe_fingerprint();
        fingerprint(&format!(
            "labby.verified-identity.binding.v1\0{}:{authenticator}{}:{}{}:{}",
            authenticator.len(),
            self.transport_credential_issuer.len(),
            self.transport_credential_issuer,
            principal.len(),
            principal,
        ))
    }
}

/// Verify Linear provenance against the currently selected inbound workspace.
pub(crate) fn verified_linear_identity(
    authenticator: Authenticator,
    transport_issuer: impl Into<String>,
    subject: &str,
    config: &crate::config::AuthConfig,
) -> Result<VerifiedIdentity, VerifiedIdentityError> {
    let Some(linear) = config.linear.as_ref().filter(|_| {
        config.mode == crate::config::AuthMode::OAuth
            && matches!(
                config.resolved_inbound_provider(),
                Ok(crate::config::InboundProviderKind::Linear)
            )
    }) else {
        return Err(VerifiedIdentityError::InvalidIdentityProvenance);
    };
    let valid_subject = subject.split_once(':').is_some_and(|(workspace, viewer)| {
        uuid::Uuid::parse_str(workspace).is_ok_and(|id| id == linear.workspace_id)
            && uuid::Uuid::parse_str(viewer).is_ok_and(|id| !id.is_nil())
    });
    if !valid_subject {
        return Err(VerifiedIdentityError::InvalidIdentityProvenance);
    }
    VerifiedIdentity::external_from_allowed_issuers(
        authenticator,
        transport_issuer,
        crate::linear::LINEAR_ISSUER,
        subject,
        [crate::linear::LINEAR_ISSUER],
    )
}

fn verified_mcp_team_identity(
    authenticator: Authenticator,
    transport_issuer: impl Into<String>,
    issuer: &str,
    subject: &str,
    config: &crate::config::AuthConfig,
) -> Result<VerifiedIdentity, VerifiedIdentityError> {
    let staff = config
        .mcp_team
        .as_ref()
        .filter(|_| {
            config.mode == crate::config::AuthMode::OAuth
                && matches!(
                    config.resolved_inbound_provider(),
                    Ok(crate::config::InboundProviderKind::McpTeam)
                )
        })
        .ok_or(VerifiedIdentityError::InvalidIdentityProvenance)?;
    if !staff.valid_subject(subject) || issuer != staff.identity_issuer() {
        return Err(VerifiedIdentityError::InvalidIdentityProvenance);
    }
    VerifiedIdentity::external_from_allowed_issuers(
        authenticator,
        transport_issuer,
        issuer,
        subject,
        [staff.identity_issuer()],
    )
}

/// The issuer of the OpenID Connect login, Authelia included, that this gateway
/// signs people in with. Its identities count only while it is the selected one.
fn selected_login_issuer(config: &crate::config::AuthConfig) -> Option<String> {
    use crate::config::InboundProviderKind::{Authelia, Oidc};
    let selected = config.mode == crate::config::AuthMode::OAuth
        && matches!(config.resolved_inbound_provider(), Ok(Authelia | Oidc));
    selected.then(|| config.inbound_issuer().ok())?
}

/// The identity of whoever holds the configured static token.
#[must_use]
#[allow(clippy::missing_panics_doc)] // the slot's name is a constant
pub fn static_bearer_identity() -> VerifiedIdentity {
    VerifiedIdentity::local_credential(Authenticator::StaticBearer, "static-bearer:primary")
        .expect("the configured static bearer slot has a stable non-empty identity")
}

/// Derive the verified identity of an OAuth browser session from the inbound
/// provider issuer it is bound to and its subject.
///
/// The one derivation for every browser-session path (the auth middleware,
/// `/auth/session`, and viewer-domain authority), so one human maps to one
/// principal however the request arrives. Linear sessions are checked against
/// the configured workspace, OpenID Connect sessions against the selected
/// issuer; Google uses the built-in issuer registry.
pub fn verified_browser_session_identity(
    identity_issuer: &str,
    subject: &str,
    config: &crate::config::AuthConfig,
) -> Result<VerifiedIdentity, VerifiedIdentityError> {
    if matches!(
        config.resolved_inbound_provider(),
        Ok(crate::config::InboundProviderKind::McpTeam)
    ) {
        verified_mcp_team_identity(
            Authenticator::BrowserSession,
            "browser-session",
            identity_issuer,
            subject,
            config,
        )
    } else if identity_issuer == crate::linear::LINEAR_ISSUER {
        verified_linear_identity(
            Authenticator::BrowserSession,
            "browser-session",
            subject,
            config,
        )
    } else if let Some(issuer) = selected_login_issuer(config) {
        VerifiedIdentity::external_from_allowed_issuers(
            Authenticator::BrowserSession,
            "browser-session",
            identity_issuer,
            subject,
            [issuer.as_str()],
        )
    } else {
        VerifiedIdentity::external(
            Authenticator::BrowserSession,
            identity_issuer,
            subject.to_string(),
        )
    }
}

/// Derive verified transport identity solely from already validated access-token claims.
pub fn verified_identity_from_access_claims(
    claims: &crate::jwt::AccessClaims,
    config: &crate::config::AuthConfig,
) -> Result<VerifiedIdentity, VerifiedIdentityError> {
    match (
        claims.identity_issuer.as_deref(),
        claims.identity_credential_id.as_deref(),
    ) {
        (Some(issuer), None)
            if matches!(
                config.resolved_inbound_provider(),
                Ok(crate::config::InboundProviderKind::McpTeam)
            ) && config.mcp_team.as_ref().is_some_and(|staff| {
                canonicalize_issuer(issuer)
                    .is_ok_and(|canonical| canonical == staff.identity_issuer())
            }) =>
        {
            verified_mcp_team_identity(
                Authenticator::OauthBearer,
                claims.iss.clone(),
                issuer,
                &claims.sub,
                config,
            )
        }
        (Some(crate::linear::LINEAR_ISSUER), None) => verified_linear_identity(
            Authenticator::OauthBearer,
            claims.iss.clone(),
            &claims.sub,
            config,
        ),
        (Some(provider_issuer), None) => VerifiedIdentity::external_from_allowed_issuers(
            Authenticator::OauthBearer,
            claims.iss.clone(),
            provider_issuer,
            claims.sub.clone(),
            std::iter::once(crate::google::GOOGLE_ISSUER).chain(
                config
                    .enterprise_issuers
                    .iter()
                    .map(|issuer| issuer.issuer.as_str())
                    .chain(selected_login_issuer(config).as_deref()),
            ),
        ),
        (None, Some(credential_id)) => VerifiedIdentity::local_credential_with_issuer(
            Authenticator::OauthBearer,
            claims.iss.clone(),
            credential_id,
        ),
        _ => Err(VerifiedIdentityError::InvalidIdentityProvenance),
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn durable_delegation_preserves_custom_provider_and_transport_facts() {
        let link = PrincipalLink::External {
            issuer: "https://identity.example/tenant".into(),
            subject: "subject".into(),
        };
        let identity = VerifiedIdentity::for_durable_delegation(
            Authenticator::OauthBearer,
            "custom-transport",
            link.clone(),
        )
        .unwrap();
        assert_eq!(identity.principal_link(), &link);
        assert_eq!(identity.transport_credential_issuer(), "custom-transport");
        assert_eq!(identity.authenticator(), Authenticator::OauthBearer);
        assert!(
            VerifiedIdentity::for_durable_delegation(
                Authenticator::OauthBearer,
                "transport",
                PrincipalLink::External {
                    issuer: "http://identity.example".into(),
                    subject: "subject".into()
                }
            )
            .is_err()
        );
    }

    use super::*;

    #[test]
    fn issuer_canonicalization_is_exact_and_preserves_valid_paths() {
        let registry = TrustedIssuerRegistry::new(["https://LOGIN.EXAMPLE.com/"])
            .expect("trusted issuer registry should be valid");
        assert_eq!(
            registry.resolve("https://login.example.com"),
            Ok(TrustedIssuer("https://login.example.com".to_string()))
        );
        assert_eq!(
            registry.resolve("https://evil.example.com"),
            Err(VerifiedIdentityError::UntrustedIssuer)
        );
        let pathful = TrustedIssuerRegistry::new(["https://login.example.com/oidc/tenant/"])
            .expect("pathful OIDC issuer should be valid");
        assert_eq!(
            pathful.resolve("https://LOGIN.example.com/oidc/tenant"),
            Ok(TrustedIssuer(
                "https://login.example.com/oidc/tenant".to_string()
            ))
        );
        for invalid in [
            "http://login.example.com",
            "https://login.example.com?tenant=one",
            "https://user@login.example.com",
            "https://login.example.com/#tenant",
        ] {
            assert_eq!(
                canonicalize_issuer(invalid),
                Err(VerifiedIdentityError::InvalidIssuer),
                "unexpected canonicalization for {invalid}"
            );
        }
    }

    #[test]
    fn binding_fingerprint_covers_all_verified_transport_facts_without_leaking_them() {
        let static_identity = VerifiedIdentity::local_credential_with_issuer(
            Authenticator::StaticBearer,
            "issuer-secret-a",
            "credential-secret",
        )
        .unwrap();
        let other_authenticator = VerifiedIdentity::local_credential_with_issuer(
            Authenticator::UnixPeer,
            "issuer-secret-a",
            "credential-secret",
        )
        .unwrap();
        let other_issuer = VerifiedIdentity::local_credential_with_issuer(
            Authenticator::StaticBearer,
            "issuer-secret-b",
            "credential-secret",
        )
        .unwrap();

        let fingerprint = static_identity.safe_binding_fingerprint();
        assert_ne!(fingerprint, other_authenticator.safe_binding_fingerprint());
        assert_ne!(fingerprint, other_issuer.safe_binding_fingerprint());
        assert_eq!(fingerprint, static_identity.safe_binding_fingerprint());
        for secret in ["issuer-secret-a", "credential-secret"] {
            assert!(!fingerprint.contains(secret));
        }
    }

    #[test]
    fn linear_identity_requires_the_current_workspace_and_a_valid_viewer() {
        let config = crate::config::AuthConfig {
            mode: crate::config::AuthMode::OAuth,
            inbound_provider: Some(crate::config::InboundProviderKind::Linear),
            linear: Some(crate::config::LinearConfig {
                client_id: "test-client".into(),
                mcp: None,
                workspace_id: "2a5332a8-b7a7-465e-aaae-fc59f8e65566".parse().unwrap(),
            }),
            ..Default::default()
        };
        let validate = |subject| {
            verified_linear_identity(
                Authenticator::OauthBearer,
                "https://lab.example.com",
                subject,
                &config,
            )
        };
        assert!(
            validate("2a5332a8-b7a7-465e-aaae-fc59f8e65566:c71908ed-cbbe-4563-accb-ad5cd0fe26ea")
                .is_ok()
        );
        for invalid in [
            "66b3c2d5-8cbd-453c-b271-d6da422baa2d:c71908ed-cbbe-4563-accb-ad5cd0fe26ea",
            "2a5332a8-b7a7-465e-aaae-fc59f8e65566:00000000-0000-0000-0000-000000000000",
            "2a5332a8-b7a7-465e-aaae-fc59f8e65566:invalid-viewer",
        ] {
            assert!(validate(invalid).is_err());
        }
    }

    #[test]
    fn browser_session_identity_accepts_linear_sessions_like_the_middleware() {
        let linear = crate::config::AuthConfig {
            mode: crate::config::AuthMode::OAuth,
            inbound_provider: Some(crate::config::InboundProviderKind::Linear),
            linear: Some(crate::config::LinearConfig {
                client_id: "test-client".into(),
                mcp: None,
                workspace_id: "2a5332a8-b7a7-465e-aaae-fc59f8e65566".parse().unwrap(),
            }),
            ..Default::default()
        };
        let subject = "2a5332a8-b7a7-465e-aaae-fc59f8e65566:c71908ed-cbbe-4563-accb-ad5cd0fe26ea";
        // A Linear session resolves through the Linear workspace check, not the Google registry.
        let identity =
            verified_browser_session_identity(crate::linear::LINEAR_ISSUER, subject, &linear)
                .expect("a Linear browser session in the configured workspace is valid");
        assert_eq!(
            identity,
            verified_linear_identity(
                Authenticator::BrowserSession,
                "browser-session",
                subject,
                &linear,
            )
            .unwrap()
        );
        // Another workspace, or Linear sessions while Linear is not the inbound provider, fail closed.
        assert!(
            verified_browser_session_identity(
                crate::linear::LINEAR_ISSUER,
                "66b3c2d5-8cbd-453c-b271-d6da422baa2d:c71908ed-cbbe-4563-accb-ad5cd0fe26ea",
                &linear,
            )
            .is_err()
        );
        let google = crate::config::AuthConfig::default();
        assert!(
            verified_browser_session_identity(crate::linear::LINEAR_ISSUER, subject, &google)
                .is_err()
        );
        // Google sessions keep the built-in issuer registry.
        assert_eq!(
            verified_browser_session_identity(
                crate::google::GOOGLE_ISSUER,
                "google-subject",
                &google
            )
            .unwrap(),
            VerifiedIdentity::external(
                Authenticator::BrowserSession,
                crate::google::GOOGLE_ISSUER,
                "google-subject",
            )
            .unwrap()
        );
    }

    /// Only the login that is selected right now vouches for its identities.
    #[test]
    fn openid_connect_identity_requires_the_selected_issuer() {
        let subject = "login-subject";
        let mut config = crate::config::AuthConfig {
            mode: crate::config::AuthMode::OAuth,
            inbound_provider: Some(crate::config::InboundProviderKind::Authelia),
            authelia: Some(crate::config::AutheliaConfig {
                issuer_url: "https://auth.example.test/".parse().unwrap(),
                client_id: "labby".into(),
                client_secret: "test-secret".into(),
                trusted_private_origin: None,
                ca_certificate_path: None,
            }),
            ..Default::default()
        };
        let accepted = |issuer: &str, config: &crate::config::AuthConfig| {
            verified_browser_session_identity(issuer, subject, config).is_ok()
        };
        // With or without the slash that its setting may end in.
        assert!(accepted("https://auth.example.test", &config));
        assert!(!accepted("https://other.example.test", &config));
        config.mode = crate::config::AuthMode::Bearer;
        assert!(!accepted("https://auth.example.test", &config));
        config.mode = crate::config::AuthMode::OAuth;

        config.authelia = None;
        config.oidc = Some(crate::config::OidcConfig {
            issuer_url: "https://login.example.test".parse().unwrap(),
            client_id: "labby".into(),
        });
        config.inbound_provider = None;
        assert!(!accepted("https://login.example.test", &config));
        config.inbound_provider = Some(crate::config::InboundProviderKind::Oidc);
        assert!(accepted("https://login.example.test", &config));
        // The login that was selected before no longer counts.
        assert!(!accepted("https://auth.example.test", &config));
        config.mode = crate::config::AuthMode::Bearer;
        assert!(!accepted("https://login.example.test", &config));
    }

    #[test]
    fn access_claim_identity_derivation_is_exact_and_rejects_ambiguous_provenance() {
        let config = crate::config::AuthConfig::default();
        let claims = |identity_issuer: Option<&str>, credential: Option<&str>, jti: &str| {
            crate::jwt::AccessClaims {
                iss: "https://lab.example.com".into(),
                sub: "opaque-subject".into(),
                aud: "https://mcp.example.com/project".into(),
                exp: usize::MAX,
                nbf: None,
                iat: 1,
                jti: jti.into(),
                scope: "mcp:read".into(),
                azp: "client".into(),
                identity_issuer: identity_issuer.map(str::to_string),
                identity_credential_id: credential.map(str::to_string),
                grant_family: None,
                cnf: None,
            }
        };
        let external = verified_identity_from_access_claims(
            &claims(Some(crate::google::GOOGLE_ISSUER), None, "jti-a"),
            &config,
        )
        .unwrap();
        assert!(matches!(
            external.principal_link(),
            PrincipalLink::External { .. }
        ));
        let local = verified_identity_from_access_claims(
            &claims(None, Some("credential-a"), "jti-b"),
            &config,
        )
        .unwrap();
        assert!(matches!(
            local.principal_link(),
            PrincipalLink::LocalCredential { .. }
        ));
        for invalid in [
            claims(None, None, "jti"),
            claims(Some("https://unconfigured.example.com"), None, "jti"),
            claims(
                Some(crate::google::GOOGLE_ISSUER),
                Some("credential"),
                "jti",
            ),
        ] {
            assert!(verified_identity_from_access_claims(&invalid, &config).is_err());
        }
    }
}

fn canonicalize_issuer(issuer: &str) -> Result<String, VerifiedIdentityError> {
    if issuer.trim().is_empty() {
        return Err(VerifiedIdentityError::EmptyIssuer);
    }
    let parsed = url::Url::parse(issuer).map_err(|_| VerifiedIdentityError::InvalidIssuer)?;
    if parsed.scheme() != "https"
        || parsed.host_str().is_none()
        || !parsed.username().is_empty()
        || parsed.password().is_some()
        || parsed.query().is_some()
        || parsed.fragment().is_some()
    {
        return Err(VerifiedIdentityError::InvalidIssuer);
    }
    let origin = parsed.origin().ascii_serialization();
    let path = parsed.path().trim_end_matches('/');
    Ok(format!("{origin}{path}"))
}

/// Invalid verified-identity input from an authentication boundary.
#[derive(Clone, Copy, Debug, Error, PartialEq, Eq)]
pub enum VerifiedIdentityError {
    /// Canonical provider issuer was empty.
    #[error("verified identity issuer must not be empty")]
    EmptyIssuer,
    /// Canonical provider issuer was not a safe HTTPS issuer URI.
    #[error("verified identity issuer must be a safe HTTPS issuer URI")]
    InvalidIssuer,
    /// Canonical provider issuer was not in the trusted registry.
    #[error("verified identity issuer is not trusted")]
    UntrustedIssuer,
    /// Trusted issuer registry contained no issuers.
    #[error("trusted issuer registry must not be empty")]
    EmptyIssuerRegistry,
    /// Transport credential issuer was empty.
    #[error("transport credential issuer must not be empty")]
    EmptyTransportIssuer,
    /// Token provenance was absent or described more than one identity kind.
    #[error("verified identity provenance must describe exactly one identity kind")]
    InvalidIdentityProvenance,
    /// Stable provider subject was empty.
    #[error("verified identity subject must not be empty")]
    EmptySubject,
    /// Stable local credential identifier was empty.
    #[error("verified identity credential ID must not be empty")]
    EmptyCredentialId,
}

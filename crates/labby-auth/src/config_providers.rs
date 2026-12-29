use serde::{Deserialize, Serialize};
use url::Url;

use crate::error::AuthError;

pub const LINEAR_CALLBACK_PATH: &str = "/auth/linear/callback";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LinearConfig {
    pub client_id: String,
    pub workspace_id: uuid::Uuid,
    /// Sign in through a configured Linear MCP upstream instead of linear.app.
    #[serde(default)]
    pub mcp: Option<LinearMcpLogin>,
}

/// The operator-configured gateway upstream that both signs the user in and
/// keeps the resulting grant. Its URL always comes from the upstream config.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LinearMcpLogin {
    pub upstream: String,
    pub url: Url,
}

/// Explicitly trusted team identity admission through an MCP worker.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpTeamConfig {
    pub mcp: LinearMcpLogin,
    pub issuer_url: Url,
}

impl std::fmt::Debug for McpTeamConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("McpTeamConfig")
            .field("upstream", &self.mcp.upstream)
            .field("worker_origin", &origin_label(&self.mcp.url))
            .field("issuer_origin", &origin_label(&self.issuer_url))
            .finish_non_exhaustive()
    }
}

impl McpTeamConfig {
    pub(crate) fn validate(&self) -> Result<(), AuthError> {
        let safe = |url: &Url| {
            url.scheme() == "https"
                && url.host_str().is_some()
                && url.username().is_empty()
                && url.password().is_none()
                && url.query().is_none()
                && url.fragment().is_none()
        };
        if !safe(&self.issuer_url)
            || !safe(&self.mcp.url)
            || (self.issuer_url.path() != "/" && self.issuer_url.path().ends_with('/'))
            || self.issuer_url.origin() != self.mcp.url.origin()
            || self.mcp.upstream.trim().is_empty()
            || [crate::linear::LINEAR_ISSUER, crate::google::GOOGLE_ISSUER]
                .contains(&self.issuer_url.as_str().trim_end_matches('/'))
        {
            return Err(AuthError::Config(
                "Verified team MCP sign-in requires an explicit HTTPS worker issuer (no trailing slash on issuer paths) and matching upstream origin".into(),
            ));
        }
        Ok(())
    }

    pub(crate) fn identity_issuer(&self) -> &str {
        if self.issuer_url.path() == "/" {
            self.issuer_url
                .as_str()
                .strip_suffix('/')
                .unwrap_or(self.issuer_url.as_str())
        } else {
            self.issuer_url.as_str()
        }
    }

    pub(crate) fn subject(&self, id: &str) -> Option<String> {
        if id.is_empty()
            || id.len() > 256
            || !id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        {
            return None;
        }
        Some(format!("mcp-team:{}:{id}", self.mcp.url))
    }

    pub(crate) fn valid_subject(&self, subject: &str) -> bool {
        subject
            .rsplit_once(':')
            .is_some_and(|(_, id)| self.subject(id).as_deref() == Some(subject))
    }
}

/// A team identity credential is linked to an exact resource namespace. The current
/// offline identity-move protocol moves between distinct issuers; it cannot
/// safely remap a changed namespace within an issuer.
pub fn validate_mcp_team_namespace_transition(
    old_provider: &str,
    old_issuer: &str,
    old_fingerprint: &str,
    provider: &str,
    issuer: &str,
    fingerprint: &str,
) -> Result<(), AuthError> {
    if old_fingerprint != "uninitialized"
        && old_issuer == issuer
        && (old_provider == "mcp_team" || provider == "mcp_team")
        && (old_provider != provider || old_fingerprint != fingerprint)
    {
        return Err(AuthError::Config("changing the verified team MCP identity namespace at the same issuer is unsupported; preserve the configured namespace or migrate to a distinct approved issuer".into()));
    }
    Ok(())
}

pub const MCP_TEAM_CALLBACK_PATH: &str = "/auth/mcp-team/callback";

pub const GOOGLE_CALLBACK_PATH: &str = "/auth/google/callback";
pub const AUTHELIA_CALLBACK_PATH: &str = "/auth/oidc/callback";
/// Some logins keep only the origin of the return address and send the browser
/// to `/login` there, so that is the return address Labby gives.
pub const OIDC_CALLBACK_PATH: &str = "/login";

/// Where a provider sends the browser back to: `callback_path` below Labby's
/// public address, which may have a path of its own.
#[must_use]
pub fn provider_return_address(public_url: &Url, callback_path: &str) -> Url {
    let mut address = public_url.clone();
    let base_path = address.path().trim_end_matches('/');
    let path = format!("{base_path}/{}", callback_path.trim_start_matches('/'));
    address.set_path(&path);
    address.set_query(None);
    address.set_fragment(None);
    address
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum InboundProviderKind {
    Google,
    Authelia,
    Linear,
    #[serde(rename = "mcp_team")]
    McpTeam,
    /// Any OpenID Connect issuer, as a public client (PKCE, no secret).
    Oidc,
}

impl InboundProviderKind {
    pub const ALL: [Self; 5] = [
        Self::Google,
        Self::Authelia,
        Self::Linear,
        Self::Oidc,
        Self::McpTeam,
    ];

    /// The value `{PREFIX}_AUTH_PROVIDER` selects this provider with.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Google => "google",
            Self::Authelia => "authelia",
            Self::Linear => "linear",
            Self::McpTeam => "mcp_team",
            Self::Oidc => "oidc",
        }
    }

    /// The provider that `value` selects, however it is capitalized.
    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|kind| kind.as_str().eq_ignore_ascii_case(value))
    }

    /// Whether the provider assertion alone is insufficient for product access.
    /// OIDC can be open to anyone; verified team MCP also requires the durable
    /// access gate because upstream team status is not Labby membership.
    #[must_use]
    pub const fn open_to_anyone(self) -> bool {
        match self {
            Self::Oidc | Self::McpTeam => true,
            Self::Google | Self::Authelia | Self::Linear => false,
        }
    }

    /// Where the provider sends the browser back to. Google's can be changed in
    /// the older setup without `{PREFIX}_AUTH_PROVIDER`.
    #[must_use]
    pub const fn callback_path(self) -> &'static str {
        match self {
            Self::Google => GOOGLE_CALLBACK_PATH,
            Self::Authelia => AUTHELIA_CALLBACK_PATH,
            Self::Linear => LINEAR_CALLBACK_PATH,
            Self::McpTeam => MCP_TEAM_CALLBACK_PATH,
            Self::Oidc => OIDC_CALLBACK_PATH,
        }
    }

    /// Whether Labby keeps the verified identity itself and renews sign-ins
    /// from it, instead of from a provider credential.
    #[cfg(feature = "http-axum")]
    pub(crate) const fn keeps_verified_identity(self) -> bool {
        matches!(
            self,
            Self::Authelia | Self::Linear | Self::Oidc | Self::McpTeam
        )
    }

    /// Whether the domain of the verified email address stands for the
    /// organization. Google asserts its own hosted domain instead.
    #[cfg(feature = "http-axum")]
    pub(crate) const fn admits_by_email_domain(self) -> bool {
        matches!(self, Self::Authelia | Self::Oidc)
    }

    /// Whether somebody the product made an administrator may hold an `:admin`
    /// scope here. At the others only the configured administrators may.
    #[cfg(feature = "http-axum")]
    pub(crate) const fn admits_durable_administrators(self) -> bool {
        match self {
            Self::Google | Self::Authelia => true,
            Self::Linear | Self::Oidc | Self::McpTeam => false,
        }
    }
}

/// Public-client registration at an OpenID Connect issuer. There is no secret:
/// PKCE and the nonce bind each sign-in.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OidcConfig {
    pub issuer_url: Url,
    pub client_id: String,
}

impl std::fmt::Debug for OidcConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OidcConfig")
            .field("issuer_origin", &origin_label(&self.issuer_url))
            .field("client_id", &self.client_id)
            .finish()
    }
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AutheliaConfig {
    pub issuer_url: Url,
    pub client_id: String,
    pub client_secret: String,
    #[serde(default)]
    pub trusted_private_origin: Option<TrustedIssuerOrigin>,
    #[serde(default)]
    pub ca_certificate_path: Option<std::path::PathBuf>,
}

impl std::fmt::Debug for AutheliaConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AutheliaConfig")
            .field("issuer_origin", &origin_label(&self.issuer_url))
            .field("client_id", &self.client_id)
            .field(
                "trusted_private_origin",
                &self.trusted_private_origin.as_ref().map(|_| "<configured>"),
            )
            .field(
                "ca_certificate_path",
                &self.ca_certificate_path.as_ref().map(|_| "<configured>"),
            )
            .finish_non_exhaustive()
    }
}

/// Operator-granted access to one exact HTTPS issuer origin.
///
/// This is deliberately not a boolean: consumers cannot use it to disable the
/// shared private-network protections for unrelated hosts or redirects.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "Url", into = "Url")]
pub struct TrustedIssuerOrigin(Url);

impl TrustedIssuerOrigin {
    pub fn new(url: Url) -> Result<Self, AuthError> {
        if url.scheme() != "https"
            || url.cannot_be_a_base()
            || !url.username().is_empty()
            || url.password().is_some()
            || url.query().is_some()
            || url.fragment().is_some()
            || !matches!(url.path(), "" | "/")
        {
            return Err(AuthError::Config(
                "trusted Authelia origin must be an exact HTTPS origin".to_string(),
            ));
        }

        let mut normalized = url;
        normalized.set_path("");
        Ok(Self(normalized))
    }

    #[must_use]
    pub fn as_url(&self) -> &Url {
        &self.0
    }
}

impl std::fmt::Debug for TrustedIssuerOrigin {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("TrustedIssuerOrigin")
            .field(&origin_label(&self.0))
            .finish()
    }
}

impl TryFrom<Url> for TrustedIssuerOrigin {
    type Error = AuthError;

    fn try_from(value: Url) -> Result<Self, Self::Error> {
        Self::new(value)
    }
}

impl From<TrustedIssuerOrigin> for Url {
    fn from(value: TrustedIssuerOrigin) -> Self {
        value.0
    }
}

fn origin_label(url: &Url) -> String {
    url.origin().ascii_serialization()
}

#[cfg(test)]
mod tests {
    use super::{AutheliaConfig, TrustedIssuerOrigin};
    use url::Url;

    #[test]
    fn authelia_debug_redacts_secret_and_issuer_path() {
        let config = AutheliaConfig {
            issuer_url: Url::parse("https://auth.example.test/secret/path").unwrap(),
            client_id: "labby".to_string(),
            client_secret: "do-not-print".to_string(),
            trusted_private_origin: None,
            ca_certificate_path: None,
        };

        let debug = format!("{config:?}");
        assert!(debug.contains("https://auth.example.test"));
        assert!(!debug.contains("do-not-print"));
        assert!(!debug.contains("secret/path"));
    }

    #[test]
    fn private_trust_accepts_only_an_exact_https_origin() {
        assert!(TrustedIssuerOrigin::new(Url::parse("https://auth.lan:9443").unwrap()).is_ok());
        for invalid in [
            "http://auth.lan",
            "https://user@auth.lan",
            "https://auth.lan/path",
            "https://auth.lan/?query=secret",
            "https://auth.lan/#fragment",
        ] {
            assert!(TrustedIssuerOrigin::new(Url::parse(invalid).unwrap()).is_err());
        }
    }
}

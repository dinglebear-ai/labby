use std::collections::HashMap;
use std::path::PathBuf;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use url::Url;

use crate::at_rest::TokenEncryptionKey;
use crate::error::AuthError;
use crate::oauth_provider::InboundProvider;

pub use crate::config_providers::{
    AUTHELIA_CALLBACK_PATH, AutheliaConfig, GOOGLE_CALLBACK_PATH, InboundProviderKind,
    LINEAR_CALLBACK_PATH, LinearConfig, MCP_TEAM_CALLBACK_PATH, McpTeamConfig, OIDC_CALLBACK_PATH,
    OidcConfig, TrustedIssuerOrigin, validate_mcp_team_namespace_transition,
};

const DEFAULT_CALLBACK_PATH: &str = GOOGLE_CALLBACK_PATH;
const DEFAULT_AUTH_DB_NAME: &str = "auth.db";
const DEFAULT_KEY_NAME: &str = "auth-jwt.pem";
const DEFAULT_ACCESS_TOKEN_TTL_SECS: u64 = 3600;
const DEFAULT_REFRESH_TOKEN_TTL_SECS: u64 = 30 * 24 * 3600;
const DEFAULT_AUTH_CODE_TTL_SECS: u64 = 300;
const DEFAULT_REGISTER_REQUESTS_PER_MINUTE: u32 = 20;
const DEFAULT_AUTHORIZE_REQUESTS_PER_MINUTE: u32 = 60;
const DEFAULT_TOKEN_REQUESTS_PER_MINUTE: u32 = 120;
const DEFAULT_MAX_PENDING_OAUTH_STATES: usize = 1024;

/// Default env-var prefix used when consumers do not specify one.
/// Backward-compatible with the original `LAB_*` env scheme.
pub const DEFAULT_ENV_PREFIX: &str = "LAB";
/// Default browser session cookie name (preserved for the lab consumer).
pub const DEFAULT_SESSION_COOKIE_NAME: &str = "lab_session";
/// Default OAuth scope label applied when callers do not request one.
/// Least-privilege scope requested when a client omits `scope`.
///
/// `lab` remains the execution scope and `lab:admin` remains the administrative
/// scope, but discovery/default authorization must not silently grant execution.
pub const DEFAULT_SCOPE: &str = "lab:read";
/// Default protected resource path (canonical MCP endpoint).
pub const DEFAULT_RESOURCE_PATH: &str = "/mcp";
/// Default browser login path mounted by the auth router.
pub const DEFAULT_LOGIN_PATH: &str = "/auth/login";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AuthMode {
    #[default]
    Bearer,
    OAuth,
}

impl AuthMode {
    /// Read a mode as `LABBY_AUTH_MODE` gives it.
    ///
    /// # Errors
    ///
    /// When `value` names no mode.
    pub fn parse(value: Option<&str>, env_key_for_diagnostics: &str) -> Result<Self, AuthError> {
        match value
            .unwrap_or("bearer")
            .trim()
            .to_ascii_lowercase()
            .as_str()
        {
            "bearer" => Ok(Self::Bearer),
            "oauth" => Ok(Self::OAuth),
            other => Err(AuthError::Config(format!(
                "{env_key_for_diagnostics} must be `bearer` or `oauth`, got `{other}`"
            ))),
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AuthModeConfig {
    pub mode: AuthMode,
}

impl AuthModeConfig {
    pub fn from_sources(
        vars: impl IntoIterator<Item = (String, String)>,
    ) -> Result<Self, AuthError> {
        Self::from_sources_with_prefix(vars, DEFAULT_ENV_PREFIX)
    }

    pub fn from_sources_with_prefix(
        vars: impl IntoIterator<Item = (String, String)>,
        env_prefix: &str,
    ) -> Result<Self, AuthError> {
        let vars = normalize(vars);
        let key = env_key(env_prefix, "AUTH_MODE");
        Ok(Self {
            mode: AuthMode::parse(vars.get(&key).map(String::as_str), &key)?,
        })
    }
}

#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GoogleConfig {
    #[serde(default)]
    pub client_id: String,
    #[serde(default)]
    pub client_secret: String,
    /// Optional absolute Google OAuth callback URL. When absent, the callback
    /// is derived from `public_url` and `callback_path`.
    #[serde(default)]
    pub callback_url: Option<Url>,
    #[serde(default = "default_callback_path")]
    pub callback_path: String,
    #[serde(default = "default_google_scopes")]
    pub scopes: Vec<String>,
}

impl std::fmt::Debug for GoogleConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GoogleConfig")
            .field("client_id", &self.client_id)
            .field("callback_url", &self.callback_url)
            .field("callback_path", &self.callback_path)
            .field("scopes", &self.scopes)
            .finish_non_exhaustive()
    }
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MachineClientConfig {
    pub client_id: String,
    #[serde(default)]
    pub client_secret: Option<String>,
    #[serde(default)]
    pub jwks: Option<serde_json::Value>,
    #[serde(default)]
    pub scopes: Vec<String>,
    #[serde(default)]
    pub resources: Vec<String>,
}

impl std::fmt::Debug for MachineClientConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MachineClientConfig")
            .field("client_id", &self.client_id)
            .field(
                "client_secret",
                &self.client_secret.as_ref().map(|_| "<redacted>"),
            )
            .field("jwks", &self.jwks.as_ref().map(|_| "<configured>"))
            .field("scopes", &self.scopes)
            .field("resources", &self.resources)
            .finish()
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct EnterpriseIssuerConfig {
    pub issuer: String,
    #[serde(default)]
    pub jwks_uri: Option<Url>,
    #[serde(default)]
    pub jwks: Option<serde_json::Value>,
    #[serde(default)]
    pub allowed_client_ids: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AuthConfig {
    pub mode: AuthMode,
    pub public_url: Option<Url>,
    pub sqlite_path: PathBuf,
    pub key_path: PathBuf,
    pub bootstrap_secret: Option<String>,
    pub allowed_client_redirect_uris: Vec<String>,
    /// Configured administrator emails permitted to log in via the inbound
    /// provider, lowercased and deduplicated. `{PREFIX}_AUTH_ADMIN_EMAIL`
    /// accepts one address or a comma-separated list. At least one is required
    /// when `mode == AuthMode::OAuth`. Additional non-admin users are granted
    /// through the SQLite-backed allowlist managed via the web UI.
    pub admin_emails: Vec<String>,
    /// Verified identity domains whose members may log in, in addition to
    /// [`Self::admin_emails`] and the SQLite-backed per-email allowlist.
    ///
    /// Google matching uses the ID token's provider-asserted `hd` claim. Authelia
    /// does not expose an equivalent hosted-domain claim, so matching uses the
    /// domain of its verified `email` claim. In both cases the evidence has been
    /// signature-checked and issuer-bound before this policy runs.
    ///
    /// Empty (the default) disables domain-based access entirely.
    pub allowed_email_domains: Vec<String>,
    /// Exact verified-email domains admitted only as browser Viewers. Never
    /// grants the legacy allowlist's administrative OAuth scopes. Default off.
    pub viewer_email_domains: Vec<String>,
    /// Exact HTTPS origins that personal upstream OAuth (`gateway.oauth.authorize`)
    /// may send the browser back to after its callback. Empty (the default)
    /// keeps the built-in result page as the only destination.
    pub personal_oauth_return_origins: Vec<String>,
    /// Explicitly selected inbound identity provider. `None` preserves legacy
    /// Google inference when Google credentials are configured.
    pub inbound_provider: Option<InboundProviderKind>,
    pub google: GoogleConfig,
    pub authelia: Option<AutheliaConfig>,
    pub linear: Option<LinearConfig>,
    pub mcp_team: Option<McpTeamConfig>,
    /// Generic OpenID Connect sign-in. Used only when `inbound_provider` names
    /// it: configuration alone never turns it on.
    pub oidc: Option<OidcConfig>,
    pub access_token_ttl: Duration,
    pub refresh_token_ttl: Duration,
    pub auth_code_ttl: Duration,
    pub register_requests_per_minute: u32,
    pub authorize_requests_per_minute: u32,
    pub token_requests_per_minute: u32,
    pub max_pending_oauth_states: usize,
    /// Compatibility mode for Codex clients affected by openai/codex#34684.
    ///
    /// When enabled, the authorization server does not advertise or emit the
    /// RFC 9207 `iss` authorization-response parameter. Standards-compliant
    /// issuer binding remains the default.
    pub codex_issuer_compatibility: bool,

    // ---- Brand / consumer-specific parameterization (see L1 bead) ----
    /// Env var prefix used for diagnostics (e.g. `"LAB"`, `"SYSLOG_MCP"`).
    /// Set via [`AuthConfigBuilder::env_prefix`] BEFORE any env reads.
    pub env_prefix: String,
    /// Default base directory for `auth.db` and `auth-jwt.pem` when the
    /// corresponding env vars are unset.
    pub default_data_dir: PathBuf,
    /// Browser session cookie name. Lab consumer leaves this at the default
    /// (`"lab_session"`); other consumers override with their own brand.
    pub session_cookie_name: String,
    /// Scopes advertised on `/.well-known/oauth-authorization-server` and
    /// `/.well-known/oauth-protected-resource`.
    pub scopes_supported: Vec<String>,
    /// Path appended to `public_url` to form the canonical resource URL
    /// returned in the protected-resource metadata document.
    pub resource_path: String,
    /// Default scope applied when `/authorize` requests omit one and the
    /// only scope accepted by the legacy single-scope validator.
    pub default_scope: String,
    /// Scopes minted into the static-bearer-derived AuthContext so legacy
    /// admin tools keep functioning when the dual-mode middleware (L2) is
    /// deployed. Lab keeps the legacy `["lab:read","lab:admin"]` defaults;
    /// syslog-mcp will override with `["syslog:read","syslog:admin"]`.
    pub static_token_scopes: Vec<String>,
    /// Path of the browser login route (typically `/auth/login`).
    pub login_path: String,
    /// Whether `POST /register` (RFC 7591 dynamic client registration) is
    /// mounted. Defaults to `false` (closed) — opt-in per consumer.
    pub enable_dynamic_registration: bool,
    /// When `true`, dual-mode middleware MUST reject the static bearer
    /// token whenever OAuth is active. Defaults to `false` (lab keeps the
    /// historical break-glass behavior); syslog-mcp overrides to `true`.
    pub disable_static_token_with_oauth: bool,
    /// At-rest encryption key for provider credentials and local refresh replay responses.
    ///
    /// When present, upstream provider refresh tokens and serialized local
    /// refresh replay responses are encrypted with ChaCha20-Poly1305 before
    /// being written to SQLite. Set via
    /// `{PREFIX}_TOKEN_ENCRYPTION_KEY` (64 hex digits or 43 base64url chars).
    /// Required in OAuth mode because neither Google broker credentials nor
    /// provider-neutral local replay material may be persisted as plaintext.
    /// Bearer-only consumers may omit it.
    pub token_encryption_key: Option<TokenEncryptionKey>,
    /// Out-of-band machine identities authorized for the optional MCP OAuth
    /// Client Credentials extension.
    pub machine_clients: Vec<MachineClientConfig>,
    /// Trusted enterprise IdPs authorized to issue ID-JAG grants.
    pub enterprise_issuers: Vec<EnterpriseIssuerConfig>,
}

impl Default for AuthConfig {
    fn default() -> Self {
        let base_dir = default_auth_dir();
        Self {
            mode: AuthMode::Bearer,
            public_url: None,
            sqlite_path: base_dir.join(DEFAULT_AUTH_DB_NAME),
            key_path: base_dir.join(DEFAULT_KEY_NAME),
            bootstrap_secret: None,
            allowed_client_redirect_uris: Vec::new(),
            admin_emails: Vec::new(),
            allowed_email_domains: Vec::new(),
            viewer_email_domains: Vec::new(),
            personal_oauth_return_origins: Vec::new(),
            inbound_provider: None,
            google: GoogleConfig::default(),
            authelia: None,
            linear: None,
            mcp_team: None,
            oidc: None,
            access_token_ttl: Duration::from_secs(DEFAULT_ACCESS_TOKEN_TTL_SECS),
            refresh_token_ttl: Duration::from_secs(DEFAULT_REFRESH_TOKEN_TTL_SECS),
            auth_code_ttl: Duration::from_secs(DEFAULT_AUTH_CODE_TTL_SECS),
            register_requests_per_minute: DEFAULT_REGISTER_REQUESTS_PER_MINUTE,
            authorize_requests_per_minute: DEFAULT_AUTHORIZE_REQUESTS_PER_MINUTE,
            token_requests_per_minute: DEFAULT_TOKEN_REQUESTS_PER_MINUTE,
            max_pending_oauth_states: DEFAULT_MAX_PENDING_OAUTH_STATES,
            codex_issuer_compatibility: false,
            env_prefix: DEFAULT_ENV_PREFIX.to_string(),
            default_data_dir: base_dir,
            session_cookie_name: DEFAULT_SESSION_COOKIE_NAME.to_string(),
            // Advertise least-privilege discovery plus the explicit execution
            // and administrative scopes. Only administrators are granted
            // `lab:admin` (`authorize::may_hold_scope`); an omitted scope
            // starts at `lab:read` and never silently gains execution.
            scopes_supported: vec![
                DEFAULT_SCOPE.to_string(),
                "lab".to_string(),
                "lab:admin".to_string(),
            ],
            resource_path: DEFAULT_RESOURCE_PATH.to_string(),
            default_scope: DEFAULT_SCOPE.to_string(),
            static_token_scopes: vec!["lab:read".to_string(), "lab:admin".to_string()],
            login_path: DEFAULT_LOGIN_PATH.to_string(),
            enable_dynamic_registration: false,
            disable_static_token_with_oauth: false,
            token_encryption_key: None,
            machine_clients: Vec::new(),
            enterprise_issuers: Vec::new(),
        }
    }
}

/// Longest `return_to` a browser login keeps, in bytes.
pub const MAX_LOGIN_RETURN_BYTES: usize = 4096;

impl AuthConfig {
    /// `path` on the address where browser logins land. Only that address
    /// holds the browser's session cookie, and it differs from `public_url`
    /// when the Google callback names another host.
    #[must_use]
    pub fn browser_url(&self, path: &str) -> Option<Url> {
        let google = matches!(
            self.inbound_provider,
            None | Some(InboundProviderKind::Google)
        );
        let (mut url, base) = match self.google.callback_url.as_ref().filter(|_| google) {
            Some(callback) => {
                let base = callback.path().strip_suffix(&self.google.callback_path);
                (callback.clone(), base.unwrap_or_default().to_owned())
            }
            None => {
                let public = self.public_url.as_ref()?;
                (public.clone(), public.path().to_owned())
            }
        };
        url.set_path(&format!("{}{path}", base.trim_end_matches('/')));
        url.set_query(None);
        url.set_fragment(None);
        Some(url)
    }

    /// Whether browser logins land on another origin than the gateway's.
    #[must_use]
    pub fn browser_uses_another_address(&self) -> bool {
        match (&self.public_url, self.browser_url("/")) {
            (Some(public), Some(browser)) => public.origin() != browser.origin(),
            _ => false,
        }
    }

    /// Whether `email` is one of the configured administrators
    /// (case-insensitive through the shared email normalization).
    #[must_use]
    pub fn is_admin_email(&self, email: &str) -> bool {
        is_listed_admin(&self.admin_emails, email)
    }

    #[cfg(feature = "http-axum")]
    pub(crate) fn viewer_domain_for_verified_email(
        &self,
        email: Option<&str>,
        verified: Option<bool>,
    ) -> Option<String> {
        if verified != Some(true) {
            return None;
        }
        let domain = plain_email_domain(email?)?;
        self.viewer_email_domains
            .iter()
            .find(|allowed| valid_viewer_domain(allowed) && allowed.eq_ignore_ascii_case(domain))
            .map(|domain| domain.to_ascii_lowercase())
    }
    /// Maximum interval before this provider must prove its identity again.
    #[cfg(any(test, feature = "http-axum"))]
    pub(crate) fn inbound_identity_ttl(&self, kind: InboundProviderKind) -> Duration {
        if matches!(
            kind,
            InboundProviderKind::Linear | InboundProviderKind::McpTeam
        ) {
            self.refresh_token_ttl.min(Duration::from_hours(24))
        } else {
            self.refresh_token_ttl
        }
    }

    pub fn inbound_provider_fingerprint(&self) -> Result<String, AuthError> {
        let selected = self.selected_inbound_provider()?;
        let kind = selected.kind();
        let issuer = self.inbound_issuer()?;
        let client_id = match selected {
            InboundProvider::Google(config) => config.client_id,
            InboundProvider::Authelia(config) => config.client_id,
            InboundProvider::Oidc(config) => config.client_id,
            InboundProvider::McpTeam(config) => {
                format!("mcp:{}:{}", config.mcp.upstream, config.mcp.url)
            }
            InboundProvider::Linear(config) => match &config.mcp {
                Some(mcp) => format!("mcp:{}:{}:{}", mcp.upstream, mcp.url, config.workspace_id),
                None => format!("{}:{}", config.client_id, config.workspace_id),
            },
        };
        let (kind, callback) = (kind.as_str(), kind.callback_path());
        Ok(crate::util::fingerprint(&format!(
            "{kind}\0{issuer}\0{client_id}\0{callback}"
        )))
    }

    /// Backward-compatible convenience: read env vars using the default
    /// `LAB` prefix. Equivalent to `AuthConfigBuilder::new().build_from_sources(vars)`.
    pub fn from_sources(
        vars: impl IntoIterator<Item = (String, String)>,
    ) -> Result<Self, AuthError> {
        AuthConfigBuilder::new().build_from_sources(vars)
    }

    fn validate(&self) -> Result<(), AuthError> {
        let prefix = &self.env_prefix;
        if !self.google.callback_path.starts_with('/') {
            return Err(AuthError::Config(format!(
                "{prefix}_GOOGLE_CALLBACK_PATH must start with `/`, got `{}`",
                self.google.callback_path
            )));
        }
        let provider_callback = match self.inbound_provider {
            Some(InboundProviderKind::Google) | None => self.google.callback_path.as_str(),
            Some(provider) => provider.callback_path(),
        };
        for (route_name, route) in [
            ("login_path", self.login_path.as_str()),
            ("resource_path", self.resource_path.as_str()),
        ] {
            if provider_callback == route {
                return Err(AuthError::Config(format!(
                    "inbound provider callback collides with {route_name}"
                )));
            }
        }
        if matches!(self.inbound_provider, Some(InboundProviderKind::Google))
            && self.google.callback_path != GOOGLE_CALLBACK_PATH
        {
            return Err(AuthError::Config(format!(
                "{prefix}_GOOGLE_CALLBACK_PATH must be {GOOGLE_CALLBACK_PATH} when {prefix}_AUTH_PROVIDER is explicit"
            )));
        }

        if !self.resource_path.starts_with('/') {
            return Err(AuthError::Config(format!(
                "resource_path must start with `/`, got `{}`",
                self.resource_path
            )));
        }
        if !self.login_path.starts_with('/') {
            return Err(AuthError::Config(format!(
                "login_path must start with `/`, got `{}`",
                self.login_path
            )));
        }
        if self.session_cookie_name.is_empty() {
            return Err(AuthError::Config(
                "session_cookie_name must not be empty".to_string(),
            ));
        }
        if self.default_scope.trim().is_empty() {
            return Err(AuthError::Config(
                "default_scope must not be empty".to_string(),
            ));
        }
        if self.scopes_supported.is_empty() {
            return Err(AuthError::Config(
                "scopes_supported must contain at least one scope".to_string(),
            ));
        }
        if !self.default_scope.split_whitespace().all(|scope| {
            self.scopes_supported
                .iter()
                .any(|supported| supported == scope)
        }) {
            return Err(AuthError::Config(format!(
                "every default_scope entry in `{}` must be listed in scopes_supported",
                self.default_scope
            )));
        }
        for client in &self.machine_clients {
            if client.client_id.trim().is_empty() {
                return Err(AuthError::Config(
                    "machine clients require client_id".to_string(),
                ));
            }
            if client.client_secret.is_some() == client.jwks.is_some() {
                return Err(AuthError::Config(
                    "machine clients require exactly one of client_secret or jwks".to_string(),
                ));
            }
            if client.resources.is_empty() {
                return Err(AuthError::Config(
                    "machine clients require at least one allowed resource".to_string(),
                ));
            }
        }
        for issuer in &self.enterprise_issuers {
            if issuer.issuer.trim().is_empty()
                || (issuer.jwks_uri.is_none() && issuer.jwks.is_none())
            {
                return Err(AuthError::Config(
                    "enterprise issuers require issuer and jwks_uri or jwks".to_string(),
                ));
            }
            if let Some(uri) = &issuer.jwks_uri
                && uri.scheme() != "https"
            {
                return Err(AuthError::Config(
                    "enterprise issuer jwks_uri must use https".to_string(),
                ));
            }
        }

        if self.viewer_email_domains.len() > 32
            || self
                .viewer_email_domains
                .iter()
                .any(|domain| !valid_viewer_domain(domain))
        {
            return Err(AuthError::Config(
                "viewer email domains must be exact ASCII DNS domains".into(),
            ));
        }
        if self.personal_oauth_return_origins.len() > 16
            || self
                .personal_oauth_return_origins
                .iter()
                .any(|origin| canonical_https_origin(origin).as_deref() != Some(origin.as_str()))
        {
            return Err(AuthError::Config(
                "personal OAuth return origins must be exact https origins (scheme, host and optional port, no path)".into(),
            ));
        }
        if !self.viewer_email_domains.is_empty()
            && (!matches!(self.mode, AuthMode::OAuth)
                || !matches!(
                    self.resolved_inbound_provider()?,
                    InboundProviderKind::Google
                ))
        {
            return Err(AuthError::Config(
                "viewer email-domain admission currently requires Google OAuth".into(),
            ));
        }
        if matches!(self.mode, AuthMode::OAuth) {
            self.validate_oauth_public_url()?;
            self.resolved_inbound_provider()?;
            if self.admin_emails.is_empty() {
                return Err(AuthError::Config(format!(
                    "{prefix}_AUTH_ADMIN_EMAIL is required when {prefix}_AUTH_MODE=oauth — \
                     set one or more comma-separated administrator emails so no \
                     account can log in unless explicitly permitted"
                )));
            }
            if !self
                .admin_emails
                .iter()
                .all(|email| is_plausible_email(email))
            {
                return Err(AuthError::Config(format!(
                    "{prefix}_AUTH_ADMIN_EMAIL entries must each be a single email address"
                )));
            }
            if self.token_encryption_key.is_none() {
                return Err(AuthError::Config(format!(
                    "{prefix}_TOKEN_ENCRYPTION_KEY is required when {prefix}_AUTH_MODE=oauth; \
                     provider credentials and local refresh replay responses must be encrypted at rest"
                )));
            }
        }

        Ok(())
    }

    pub(crate) fn validate_oauth_public_url(&self) -> Result<(), AuthError> {
        let prefix = &self.env_prefix;
        let Some(url) = self.public_url.as_ref() else {
            return Err(AuthError::Config(format!(
                "{prefix}_PUBLIC_URL is required when {prefix}_AUTH_MODE=oauth"
            )));
        };
        if !url.username().is_empty()
            || url.password().is_some()
            || url.query().is_some()
            || url.fragment().is_some()
        {
            return Err(AuthError::Config(format!(
                "{prefix}_PUBLIC_URL must not contain user information, a query, or a fragment"
            )));
        }
        if url.scheme() != "https" && !is_loopback_http_url(url) {
            return Err(AuthError::Config(format!(
                "{prefix}_PUBLIC_URL must use https when {prefix}_AUTH_MODE=oauth, except for loopback development origins"
            )));
        }
        Ok(())
    }

    /// Resolve legacy Google-only configuration and the explicit v1 provider
    /// selector to one deterministic provider.
    pub fn resolved_inbound_provider(&self) -> Result<InboundProviderKind, AuthError> {
        let prefix = &self.env_prefix;
        let google_configured =
            !self.google.client_id.is_empty() || !self.google.client_secret.is_empty();
        let authelia_configured = self.authelia.is_some();
        let linear_configured = self.linear.is_some();
        let oidc_configured = self.oidc.is_some();
        let mcp_team_configured = self.mcp_team.is_some();
        if [
            google_configured,
            authelia_configured,
            linear_configured,
            oidc_configured,
            mcp_team_configured,
        ]
        .into_iter()
        .filter(|configured| *configured)
        .count()
            > 1
        {
            return Err(AuthError::Config(format!(
                "{prefix} inbound OAuth config is ambiguous; configure exactly one provider"
            )));
        }

        if linear_configured
            && (!self.allowed_email_domains.is_empty() || !self.viewer_email_domains.is_empty())
        {
            return Err(AuthError::Config(format!(
                "{prefix} Linear inbound OAuth requires explicit email admission; domain policies are not supported"
            )));
        }
        if mcp_team_configured
            && (!self.allowed_email_domains.is_empty() || !self.viewer_email_domains.is_empty())
        {
            return Err(AuthError::Config(format!(
                "{prefix} Verified team MCP inbound OAuth requires explicit email admission; domain policies are not supported"
            )));
        }

        let selected = self.inbound_provider.or({
            if google_configured {
                Some(InboundProviderKind::Google)
            } else if authelia_configured {
                Some(InboundProviderKind::Authelia)
            } else if linear_configured {
                Some(InboundProviderKind::Linear)
            } else {
                None
            }
        });

        match selected {
            Some(InboundProviderKind::Google) if google_configured && !authelia_configured => {
                if self.google.client_id.is_empty() || self.google.client_secret.is_empty() {
                    return Err(AuthError::Config(format!(
                        "{prefix}_GOOGLE_CLIENT_ID and {prefix}_GOOGLE_CLIENT_SECRET must both be set"
                    )));
                }
                Ok(InboundProviderKind::Google)
            }
            Some(InboundProviderKind::Authelia) if authelia_configured && !google_configured => {
                self.validate_authelia()?;
                Ok(InboundProviderKind::Authelia)
            }
            Some(InboundProviderKind::Linear)
                if self.linear.as_ref().is_some_and(|config| {
                    (config.mcp.is_some() || !config.client_id.trim().is_empty())
                        && !config.workspace_id.is_nil()
                }) =>
            {
                Ok(InboundProviderKind::Linear)
            }
            Some(InboundProviderKind::Linear) => Err(AuthError::Config(format!(
                "{prefix}_LINEAR_WORKSPACE_ID and either {prefix}_LINEAR_CLIENT_ID or {prefix}_LINEAR_MCP_UPSTREAM must be set for Linear"
            ))),
            Some(InboundProviderKind::Google) => Err(AuthError::Config(format!(
                "{prefix}_AUTH_PROVIDER selects google but Google credentials are not configured"
            ))),
            Some(InboundProviderKind::Authelia) => Err(AuthError::Config(format!(
                "{prefix}_AUTH_PROVIDER selects authelia but Authelia credentials are not configured"
            ))),
            Some(InboundProviderKind::McpTeam) => {
                self.mcp_team.as_ref().ok_or_else(|| AuthError::Config(format!("{prefix}_MCP_TEAM_UPSTREAM and {prefix}_MCP_TEAM_ISSUER_URL are required")))?.validate()?;
                Ok(InboundProviderKind::McpTeam)
            }
            Some(InboundProviderKind::Oidc) => {
                self.validate_oidc()?;
                Ok(InboundProviderKind::Oidc)
            }
            None if mcp_team_configured => Err(AuthError::Config(format!(
                "{prefix}_MCP_TEAM_* settings require explicit {prefix}_AUTH_PROVIDER=mcp_team"
            ))),
            None if oidc_configured => Err(AuthError::Config(format!(
                "{prefix}_OIDC_* settings are present but not selected; set {prefix}_AUTH_PROVIDER=oidc to sign in with them"
            ))),
            None => Err(AuthError::Config(format!(
                "{prefix}_AUTH_MODE=oauth requires one configured inbound provider"
            ))),
        }
    }

    /// The issuer that identities from the selected provider carry.
    pub fn inbound_issuer(&self) -> Result<String, AuthError> {
        Ok(match self.selected_inbound_provider()? {
            InboundProvider::Google(_) => crate::google::GOOGLE_ISSUER.to_owned(),
            InboundProvider::Linear(_) => crate::linear::LINEAR_ISSUER.to_owned(),
            InboundProvider::McpTeam(config) => config.identity_issuer().to_owned(),
            InboundProvider::Authelia(login) => {
                login.issuer_url.as_str().trim_end_matches('/').to_owned()
            }
            InboundProvider::Oidc(login) => {
                login.issuer_url.as_str().trim_end_matches('/').to_owned()
            }
        })
    }

    /// Return the concrete validated provider configuration selected for this
    /// process. This is the closed runtime dispatch boundary used by later
    /// provider implementations.
    pub fn selected_inbound_provider(&self) -> Result<InboundProvider, AuthError> {
        match self.resolved_inbound_provider()? {
            InboundProviderKind::Google => Ok(InboundProvider::Google(self.google.clone())),
            InboundProviderKind::Oidc => self
                .oidc
                .clone()
                .map(InboundProvider::Oidc)
                .ok_or_else(|| AuthError::Config("OIDC configuration is incomplete".into())),
            InboundProviderKind::McpTeam => self
                .mcp_team
                .clone()
                .map(InboundProvider::McpTeam)
                .ok_or_else(|| {
                    AuthError::Config("Verified team MCP configuration is incomplete".into())
                }),
            InboundProviderKind::Linear => self
                .linear
                .clone()
                .map(InboundProvider::Linear)
                .ok_or_else(|| AuthError::Config("Linear configuration is incomplete".into())),
            InboundProviderKind::Authelia => Ok(InboundProvider::Authelia(
                self.authelia.clone().ok_or_else(|| {
                    AuthError::Config(format!(
                        "{}_AUTH_PROVIDER selects an incomplete provider",
                        self.env_prefix
                    ))
                })?,
            )),
        }
    }

    fn validate_authelia(&self) -> Result<(), AuthError> {
        let prefix = &self.env_prefix;
        let config = self.authelia.as_ref().ok_or_else(|| {
            AuthError::Config(format!("{prefix} Authelia configuration is incomplete"))
        })?;
        if config.client_id.is_empty() || config.client_secret.is_empty() {
            return Err(AuthError::Config(format!(
                "{prefix}_AUTHELIA_CLIENT_ID and {prefix}_AUTHELIA_CLIENT_SECRET must both be set"
            )));
        }
        validate_issuer_url(&config.issuer_url, &format!("{prefix}_AUTHELIA_ISSUER_URL"))?;
        if let Some(trust) = &config.trusted_private_origin
            && config.issuer_url.origin() != trust.as_url().origin()
        {
            return Err(AuthError::Config(format!(
                "{prefix}_AUTHELIA_TRUSTED_PRIVATE_ORIGIN must exactly match the issuer origin"
            )));
        }
        Ok(())
    }

    fn validate_oidc(&self) -> Result<(), AuthError> {
        let prefix = &self.env_prefix;
        let config = self.oidc.as_ref().ok_or_else(|| {
            AuthError::Config(format!(
                "{prefix}_AUTH_PROVIDER selects oidc but {prefix}_OIDC_ISSUER_URL and {prefix}_OIDC_CLIENT_ID are not configured"
            ))
        })?;
        if config.client_id.is_empty() {
            return Err(AuthError::Config(format!(
                "{prefix}_OIDC_CLIENT_ID must be set"
            )));
        }
        validate_issuer_url(&config.issuer_url, &format!("{prefix}_OIDC_ISSUER_URL"))?;
        // This list decides which of the login's users belong to the company, so
        // an entry that is not one exact domain must stop the gateway.
        if !self
            .allowed_email_domains
            .iter()
            .all(|domain| valid_viewer_domain(domain))
        {
            return Err(AuthError::Config(format!(
                "{prefix}_AUTH_ALLOWED_EMAIL_DOMAINS entries must each be one exact domain, such as example.com"
            )));
        }
        Ok(())
    }
}

/// An issuer must be HTTPS and carry nothing a log could leak. The message
/// names the setting, never its value.
fn validate_issuer_url(issuer: &Url, setting: &str) -> Result<(), AuthError> {
    if issuer.scheme() != "https" {
        return Err(AuthError::Config(format!("{setting} must use https")));
    }
    if issuer.cannot_be_a_base()
        || issuer.host().is_none()
        || !issuer.username().is_empty()
        || issuer.password().is_some()
        || issuer.query().is_some()
        || issuer.fragment().is_some()
    {
        return Err(AuthError::Config(format!(
            "{setting} must be an HTTPS issuer URL without credentials, query, or fragment"
        )));
    }
    Ok(())
}

/// Serialize `value` as an origin when it is an https URL naming only a scheme,
/// host and optional port. Paths other than `/`, queries, fragments and
/// userinfo are rejected so a configured entry cannot hide a narrower target.
fn canonical_https_origin(value: &str) -> Option<String> {
    let url = Url::parse(value.trim()).ok()?;
    let bare = url.scheme() == "https"
        && url.username().is_empty()
        && url.password().is_none()
        && url.host_str().is_some_and(|host| !host.contains('*'))
        && matches!(url.path(), "" | "/")
        && url.query().is_none()
        && url.fragment().is_none();
    bare.then(|| url.origin().ascii_serialization())
}

/// Longest accepted personal OAuth return URL, so a stored destination cannot
/// produce a `Location` header a reverse proxy refuses.
const MAX_PERSONAL_OAUTH_RETURN_BYTES: usize = 2048;

/// Query keys the callback appends to report the outcome. A destination that
/// already carries one could pre-set a misleading result, so it is refused.
const PERSONAL_OAUTH_RESULT_KEYS: [&str; 3] = ["upstream", "status", "error_kind"];

/// Whether a browser may be returned to `candidate` after personal upstream
/// OAuth: an https URL of at most 2 KiB, without userinfo, fragment or the
/// callback's own result keys, whose origin exactly matches one configured
/// origin. Loopback and custom schemes are not implied.
#[must_use]
pub fn personal_oauth_return_allowed(origins: &[String], candidate: &str) -> bool {
    if candidate.len() > MAX_PERSONAL_OAUTH_RETURN_BYTES {
        return false;
    }
    let Ok(url) = Url::parse(candidate) else {
        return false;
    };
    if url.scheme() != "https"
        || !url.username().is_empty()
        || url.password().is_some()
        || url.fragment().is_some()
        || url
            .query_pairs()
            .any(|(key, _)| PERSONAL_OAUTH_RESULT_KEYS.contains(&key.as_ref()))
    {
        return false;
    }
    let origin = url.origin().ascii_serialization();
    origins.iter().any(|allowed| allowed == &origin)
}

/// The domain of an address with exactly one `@`, a name before it and one plain
/// domain after it. Anything a parser could read two ways has none.
#[cfg(feature = "http-axum")]
pub(crate) fn plain_email_domain(email: &str) -> Option<&str> {
    if email.len() > 320
        || !email.is_ascii()
        || email
            .bytes()
            .any(|byte| byte.is_ascii_whitespace() || byte.is_ascii_control())
    {
        return None;
    }
    let (local, domain) = email.split_once('@')?;
    (!local.is_empty() && !domain.contains('@') && valid_viewer_domain(domain)).then_some(domain)
}

fn valid_viewer_domain(domain: &str) -> bool {
    domain.len() <= 253
        && domain.contains('.')
        && domain.is_ascii()
        && domain.split('.').all(|label| {
            !label.is_empty()
                && label.len() <= 63
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
        })
}

pub(crate) fn is_loopback_http_url(url: &Url) -> bool {
    url.scheme() == "http"
        && match url.host() {
            Some(url::Host::Ipv4(address)) => address.is_loopback(),
            Some(url::Host::Ipv6(address)) => address.is_loopback(),
            Some(url::Host::Domain(host)) => host.eq_ignore_ascii_case("localhost"),
            None => false,
        }
}

/// Consuming builder for [`AuthConfig`]. The `env_prefix` MUST be set BEFORE
/// any env-driven `build_*` call; builder methods themselves do not read env.
///
/// ```ignore
/// let cfg = AuthConfigBuilder::new()
///     .env_prefix("SYSLOG_MCP")
///     .session_cookie_name("syslog_session")
///     .scopes_supported(vec!["syslog:read".to_string(), "syslog:admin".to_string()])
///     .resource_path("/mcp")
///     .default_scope("syslog:read")
///     .static_token_scopes(vec!["syslog:read".to_string(), "syslog:admin".to_string()])
///     .disable_static_token_with_oauth(true)
///     .build_from_sources(std::env::vars())?;
/// ```
#[derive(Clone, Debug)]
pub struct AuthConfigBuilder {
    env_prefix: String,
    default_data_dir: Option<PathBuf>,
    session_cookie_name: String,
    scopes_supported: Vec<String>,
    resource_path: String,
    default_scope: String,
    static_token_scopes: Vec<String>,
    login_path: String,
    enable_dynamic_registration: bool,
    disable_static_token_with_oauth: bool,
}

impl Default for AuthConfigBuilder {
    fn default() -> Self {
        Self::new()
    }
}

impl AuthConfigBuilder {
    pub fn new() -> Self {
        Self {
            env_prefix: DEFAULT_ENV_PREFIX.to_string(),
            default_data_dir: None,
            session_cookie_name: DEFAULT_SESSION_COOKIE_NAME.to_string(),
            scopes_supported: vec![
                DEFAULT_SCOPE.to_string(),
                "lab".to_string(),
                "lab:admin".to_string(),
            ],
            resource_path: DEFAULT_RESOURCE_PATH.to_string(),
            default_scope: DEFAULT_SCOPE.to_string(),
            static_token_scopes: vec!["lab:read".to_string(), "lab:admin".to_string()],
            login_path: DEFAULT_LOGIN_PATH.to_string(),
            enable_dynamic_registration: false,
            disable_static_token_with_oauth: false,
        }
    }

    #[must_use]
    pub fn env_prefix(mut self, prefix: impl Into<String>) -> Self {
        self.env_prefix = prefix.into();
        self
    }

    #[must_use]
    pub fn default_data_dir(mut self, dir: impl Into<PathBuf>) -> Self {
        self.default_data_dir = Some(dir.into());
        self
    }

    #[must_use]
    pub fn session_cookie_name(mut self, name: impl Into<String>) -> Self {
        self.session_cookie_name = name.into();
        self
    }

    #[must_use]
    pub fn scopes_supported(mut self, scopes: Vec<String>) -> Self {
        self.scopes_supported = scopes;
        self
    }

    #[must_use]
    pub fn resource_path(mut self, path: impl Into<String>) -> Self {
        self.resource_path = path.into();
        self
    }

    #[must_use]
    pub fn default_scope(mut self, scope: impl Into<String>) -> Self {
        self.default_scope = scope.into();
        self
    }

    #[must_use]
    pub fn static_token_scopes(mut self, scopes: Vec<String>) -> Self {
        self.static_token_scopes = scopes;
        self
    }

    #[must_use]
    pub fn login_path(mut self, path: impl Into<String>) -> Self {
        self.login_path = path.into();
        self
    }

    #[must_use]
    pub const fn enable_dynamic_registration(mut self, enabled: bool) -> Self {
        self.enable_dynamic_registration = enabled;
        self
    }

    #[must_use]
    pub const fn disable_static_token_with_oauth(mut self, disabled: bool) -> Self {
        self.disable_static_token_with_oauth = disabled;
        self
    }

    /// Read configuration from the supplied env-style key/value pairs using
    /// the configured `env_prefix`, then validate and return [`AuthConfig`].
    pub fn build_from_sources(
        self,
        vars: impl IntoIterator<Item = (String, String)>,
    ) -> Result<AuthConfig, AuthError> {
        let vars = normalize(vars);
        let prefix = self.env_prefix.clone();
        let key_mode = env_key(&prefix, "AUTH_MODE");
        let key_admin = env_key(&prefix, "AUTH_ADMIN_EMAIL");
        let key_public_url = env_key(&prefix, "PUBLIC_URL");
        let key_db = env_key(&prefix, "AUTH_SQLITE_PATH");
        let key_keypath = env_key(&prefix, "AUTH_KEY_PATH");
        let key_secret = env_key(&prefix, "AUTH_BOOTSTRAP_SECRET");
        let key_redirects = env_key(&prefix, "AUTH_ALLOWED_REDIRECT_URIS");
        let key_g_id = env_key(&prefix, "GOOGLE_CLIENT_ID");
        let key_g_secret = env_key(&prefix, "GOOGLE_CLIENT_SECRET");
        let key_g_callback_url = env_key(&prefix, "GOOGLE_CALLBACK_URL");
        let key_g_callback = env_key(&prefix, "GOOGLE_CALLBACK_PATH");
        let key_g_scopes = env_key(&prefix, "GOOGLE_SCOPES");
        let key_provider = env_key(&prefix, "AUTH_PROVIDER");
        let key_a_issuer = env_key(&prefix, "AUTHELIA_ISSUER_URL");
        let key_a_id = env_key(&prefix, "AUTHELIA_CLIENT_ID");
        let key_a_secret = env_key(&prefix, "AUTHELIA_CLIENT_SECRET");
        let key_a_private_origin = env_key(&prefix, "AUTHELIA_TRUSTED_PRIVATE_ORIGIN");
        let key_a_ca = env_key(&prefix, "AUTHELIA_CA_CERT_PATH");
        let key_at_ttl = env_key(&prefix, "AUTH_ACCESS_TOKEN_TTL_SECS");
        let key_rt_ttl = env_key(&prefix, "AUTH_REFRESH_TOKEN_TTL_SECS");
        let key_code_ttl = env_key(&prefix, "AUTH_CODE_TTL_SECS");
        let key_reg_rpm = env_key(&prefix, "AUTH_REGISTER_REQUESTS_PER_MINUTE");
        let key_az_rpm = env_key(&prefix, "AUTH_AUTHORIZE_REQUESTS_PER_MINUTE");
        let key_token_rpm = env_key(&prefix, "AUTH_TOKEN_REQUESTS_PER_MINUTE");
        let key_max_pending = env_key(&prefix, "AUTH_MAX_PENDING_OAUTH_STATES");
        let key_codex_issuer_compatibility = env_key(&prefix, "AUTH_CODEX_ISSUER_COMPATIBILITY");
        let key_enc_key = env_key(&prefix, "TOKEN_ENCRYPTION_KEY");
        let key_allowed_domains = env_key(&prefix, "AUTH_ALLOWED_EMAIL_DOMAINS");
        let key_viewer_domains = env_key(&prefix, "AUTH_VIEWER_EMAIL_DOMAINS");
        let key_return_origins = env_key(&prefix, "AUTH_PERSONAL_OAUTH_RETURN_ORIGINS");
        let key_scopes_supported = env_key(&prefix, "AUTH_SCOPES_SUPPORTED");
        let key_machine_clients = env_key(&prefix, "AUTH_MACHINE_CLIENTS_JSON");
        let key_enterprise_issuers = env_key(&prefix, "AUTH_ENTERPRISE_ISSUERS_JSON");

        let mode = AuthMode::parse(vars.get(&key_mode).map(String::as_str), &key_mode)?;
        let admin_emails = read_string(&vars, &key_admin)
            .map(|raw| parse_admin_emails(&raw))
            .unwrap_or_default();
        let inbound_provider = read_string(&vars, &key_provider)
            .map(|provider| {
                InboundProviderKind::parse(&provider).ok_or_else(|| {
                    AuthError::Config(format!(
                        "{key_provider} must be google, authelia, linear, oidc, or mcp_team"
                    ))
                })
            })
            .transpose()?;
        let key_l_id = env_key(&prefix, "LINEAR_CLIENT_ID");
        let key_l_workspace = env_key(&prefix, "LINEAR_WORKSPACE_ID");
        let key_l_upstream = env_key(&prefix, "LINEAR_MCP_UPSTREAM");
        let key_l_url = env_key(&prefix, "LINEAR_MCP_URL");
        let linear_id = read_string(&vars, &key_l_id);
        let linear_workspace = read_string(&vars, &key_l_workspace);
        let linear_mcp = match (
            read_string(&vars, &key_l_upstream),
            read_url(&vars, &key_l_url)?,
        ) {
            (Some(upstream), Some(url)) => {
                Some(crate::config_providers::LinearMcpLogin { upstream, url })
            }
            (None, None) => None,
            _ => {
                return Err(AuthError::Config(format!(
                    "{key_l_upstream} must name a configured gateway upstream with a URL"
                )));
            }
        };
        let linear = (linear_id.is_some() || linear_workspace.is_some() || linear_mcp.is_some())
            .then(|| -> Result<LinearConfig, AuthError> {
                Ok(LinearConfig {
                    client_id: linear_id.unwrap_or_default(),
                    mcp: linear_mcp,
                    workspace_id: linear_workspace
                        .as_deref()
                        .and_then(|value| value.parse().ok())
                        .ok_or_else(|| {
                            AuthError::Config(format!(
                                "{key_l_workspace} must be a Linear workspace UUID"
                            ))
                        })?,
                })
            })
            .transpose()?;
        let staff_upstream = read_string(&vars, &env_key(&prefix, "MCP_TEAM_UPSTREAM"));
        let staff_url = read_url(&vars, &env_key(&prefix, "MCP_TEAM_URL"))?;
        let staff_issuer = read_url(&vars, &env_key(&prefix, "MCP_TEAM_ISSUER_URL"))?;
        let mcp_team = match (staff_upstream, staff_url, staff_issuer) {
            (Some(upstream), Some(url), Some(issuer_url)) => Some(McpTeamConfig {
                mcp: crate::config_providers::LinearMcpLogin { upstream, url },
                issuer_url,
            }),
            (None, None, None) => None,
            _ => {
                return Err(AuthError::Config(
                    "Verified team MCP requires a named OAuth upstream and explicit trusted issuer"
                        .into(),
                ));
            }
        };
        let key_o_issuer = env_key(&prefix, "OIDC_ISSUER_URL");
        let oidc_issuer = read_url(&vars, &key_o_issuer)?;
        let oidc_client_id = read_string(&vars, &env_key(&prefix, "OIDC_CLIENT_ID"));
        let oidc = (oidc_issuer.is_some() || oidc_client_id.is_some())
            .then(|| -> Result<OidcConfig, AuthError> {
                Ok(OidcConfig {
                    issuer_url: oidc_issuer.ok_or_else(|| {
                        AuthError::Config(format!("{key_o_issuer} is required for OIDC sign-in"))
                    })?,
                    client_id: oidc_client_id.unwrap_or_default(),
                })
            })
            .transpose()?;
        let authelia_issuer = read_url(&vars, &key_a_issuer)?;
        let authelia_client_id = read_string(&vars, &key_a_id);
        let authelia_client_secret = read_string(&vars, &key_a_secret);
        let authelia_private_origin = read_url(&vars, &key_a_private_origin)?
            .map(TrustedIssuerOrigin::new)
            .transpose()?;
        let authelia_configured = authelia_issuer.is_some()
            || authelia_client_id.is_some()
            || authelia_client_secret.is_some()
            || authelia_private_origin.is_some();
        let authelia = authelia_configured
            .then(|| -> Result<AutheliaConfig, AuthError> {
                let issuer_url = authelia_issuer.ok_or_else(|| {
                    AuthError::Config(format!("{key_a_issuer} is required for Authelia"))
                })?;
                Ok(AutheliaConfig {
                    issuer_url,
                    client_id: authelia_client_id.unwrap_or_default(),
                    client_secret: authelia_client_secret.unwrap_or_default(),
                    trusted_private_origin: authelia_private_origin,
                    ca_certificate_path: read_path(&vars, &key_a_ca),
                })
            })
            .transpose()?;
        let base_dir = self
            .default_data_dir
            .clone()
            .unwrap_or_else(default_auth_dir);
        let config = AuthConfig {
            mode,
            public_url: read_url(&vars, &key_public_url)?,
            sqlite_path: read_path(&vars, &key_db)
                .unwrap_or_else(|| base_dir.join(DEFAULT_AUTH_DB_NAME)),
            key_path: read_path(&vars, &key_keypath)
                .unwrap_or_else(|| base_dir.join(DEFAULT_KEY_NAME)),
            bootstrap_secret: read_string(&vars, &key_secret),
            allowed_client_redirect_uris: read_csv(&vars, &key_redirects).unwrap_or_default(),
            admin_emails,
            viewer_email_domains: read_csv(&vars, &key_viewer_domains)
                .map(|domains| {
                    domains
                        .into_iter()
                        .map(|domain| domain.trim().to_ascii_lowercase())
                        .collect()
                })
                .unwrap_or_default(),
            personal_oauth_return_origins: read_csv(&vars, &key_return_origins)
                .map(|origins| {
                    origins
                        .into_iter()
                        .map(|origin| canonical_https_origin(&origin).unwrap_or(origin))
                        .collect()
                })
                .unwrap_or_default(),
            allowed_email_domains: read_csv(&vars, &key_allowed_domains)
                .map(|domains| {
                    domains
                        .into_iter()
                        .map(|d| d.trim().trim_start_matches('@').to_ascii_lowercase())
                        .filter(|d| !d.is_empty())
                        .collect()
                })
                .unwrap_or_default(),
            inbound_provider,
            google: GoogleConfig {
                client_id: read_string(&vars, &key_g_id).unwrap_or_default(),
                client_secret: read_string(&vars, &key_g_secret).unwrap_or_default(),
                callback_url: read_url(&vars, &key_g_callback_url)?,
                callback_path: read_string(&vars, &key_g_callback)
                    .unwrap_or_else(|| DEFAULT_CALLBACK_PATH.to_string()),
                scopes: read_csv(&vars, &key_g_scopes).unwrap_or_else(default_google_scopes),
            },
            authelia,
            linear,
            mcp_team,
            oidc,
            access_token_ttl: Duration::from_secs(
                read_u64(&vars, &key_at_ttl)?.unwrap_or(DEFAULT_ACCESS_TOKEN_TTL_SECS),
            ),
            refresh_token_ttl: Duration::from_secs(
                read_u64(&vars, &key_rt_ttl)?.unwrap_or(DEFAULT_REFRESH_TOKEN_TTL_SECS),
            ),
            auth_code_ttl: Duration::from_secs(
                read_u64(&vars, &key_code_ttl)?.unwrap_or(DEFAULT_AUTH_CODE_TTL_SECS),
            ),
            register_requests_per_minute: read_u32(&vars, &key_reg_rpm)?
                .unwrap_or(DEFAULT_REGISTER_REQUESTS_PER_MINUTE),
            authorize_requests_per_minute: read_u32(&vars, &key_az_rpm)?
                .unwrap_or(DEFAULT_AUTHORIZE_REQUESTS_PER_MINUTE),
            token_requests_per_minute: read_u32(&vars, &key_token_rpm)?
                .unwrap_or(DEFAULT_TOKEN_REQUESTS_PER_MINUTE),
            max_pending_oauth_states: read_usize(&vars, &key_max_pending)?
                .unwrap_or(DEFAULT_MAX_PENDING_OAUTH_STATES),
            codex_issuer_compatibility: read_bool(&vars, &key_codex_issuer_compatibility)?
                .unwrap_or(false),
            env_prefix: prefix,
            default_data_dir: base_dir,
            session_cookie_name: self.session_cookie_name,
            // The canonical resource's advertised/accepted scope vocabulary.
            // Overridable because clients do not all speak the same one: a
            // protected MCP route can be given `mcp:read`/`mcp:write` in
            // config, but the canonical resource short-circuits route lookup in
            // `validate_scope`, so without this an MCP client that asks for the
            // spec scopes against the root endpoint is refused with no
            // configuration available to accept it.
            scopes_supported: read_csv(&vars, &key_scopes_supported)
                .unwrap_or(self.scopes_supported),
            resource_path: self.resource_path,
            default_scope: self.default_scope,
            static_token_scopes: self.static_token_scopes,
            login_path: self.login_path,
            enable_dynamic_registration: self.enable_dynamic_registration,
            disable_static_token_with_oauth: self.disable_static_token_with_oauth,
            token_encryption_key: read_string(&vars, &key_enc_key)
                .map(|raw| {
                    TokenEncryptionKey::from_encoded(&raw)
                        .map_err(|e| AuthError::Config(format!("invalid {key_enc_key}: {e}")))
                })
                .transpose()?,
            machine_clients: read_json(&vars, &key_machine_clients)?.unwrap_or_default(),
            enterprise_issuers: read_json(&vars, &key_enterprise_issuers)?.unwrap_or_default(),
        };

        config.validate()?;
        Ok(config)
    }
}

fn env_key(prefix: &str, suffix: &str) -> String {
    let trimmed = prefix.trim_end_matches('_');
    if trimmed.is_empty() {
        suffix.to_string()
    } else {
        format!("{trimmed}_{suffix}")
    }
}

fn normalize(vars: impl IntoIterator<Item = (String, String)>) -> HashMap<String, String> {
    vars.into_iter()
        .filter_map(|(key, value)| {
            let trimmed = value.trim();
            if trimmed.is_empty() {
                None
            } else {
                Some((key, trimmed.to_string()))
            }
        })
        .collect()
}

fn default_auth_dir() -> PathBuf {
    home_dir().map_or_else(|| PathBuf::from(".labby"), |home| home.join(".labby"))
}

fn home_dir() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
}

fn default_callback_path() -> String {
    DEFAULT_CALLBACK_PATH.to_string()
}

fn default_google_scopes() -> Vec<String> {
    vec![
        "openid".to_string(),
        "email".to_string(),
        "profile".to_string(),
    ]
}

fn read_string(vars: &HashMap<String, String>, key: &str) -> Option<String> {
    vars.get(key).cloned()
}

fn read_path(vars: &HashMap<String, String>, key: &str) -> Option<PathBuf> {
    read_string(vars, key).map(PathBuf::from)
}

fn read_csv(vars: &HashMap<String, String>, key: &str) -> Option<Vec<String>> {
    read_string(vars, key).map(|value| {
        value
            .split(',')
            .map(str::trim)
            .filter(|entry| !entry.is_empty())
            .map(ToOwned::to_owned)
            .collect()
    })
}

/// Whether `email` appears in `admin_emails`, both sides folded with
/// [`crate::util::normalize_email`]. The one comparison every admin check
/// shares.
#[must_use]
pub fn is_listed_admin(admin_emails: &[String], email: &str) -> bool {
    let email = crate::util::normalize_email(email);
    !email.is_empty()
        && admin_emails
            .iter()
            .any(|admin| crate::util::normalize_email(admin) == email)
}

/// Parse `{PREFIX}_AUTH_ADMIN_EMAIL`: one address or a comma-separated list,
/// each entry folded with [`crate::util::normalize_email`], with blanks and
/// duplicates dropped. Order is preserved so the first entry stays first.
#[must_use]
pub fn parse_admin_emails(raw: &str) -> Vec<String> {
    let mut emails: Vec<String> = Vec::new();
    for entry in raw.split(',') {
        let email = crate::util::normalize_email(entry);
        if !email.is_empty() && !emails.contains(&email) {
            emails.push(email);
        }
    }
    emails
}

/// Structural check only: exactly one `@` with non-empty local and domain
/// parts and no whitespace. Provider email verification is the real proof.
#[must_use]
pub fn is_plausible_email(email: &str) -> bool {
    match email.split_once('@') {
        Some((local, domain)) => {
            !local.is_empty()
                && !domain.is_empty()
                && !domain.contains('@')
                && !email.chars().any(char::is_whitespace)
        }
        None => false,
    }
}

fn read_url(vars: &HashMap<String, String>, key: &str) -> Result<Option<Url>, AuthError> {
    read_string(vars, key)
        .map(|value| {
            Url::parse(&value)
                .map_err(|error| AuthError::Config(format!("{key} must be a valid URL: {error}")))
        })
        .transpose()
}

fn read_json<T: serde::de::DeserializeOwned>(
    vars: &HashMap<String, String>,
    key: &str,
) -> Result<Option<T>, AuthError> {
    read_string(vars, key)
        .map(|value| {
            serde_json::from_str(&value)
                .map_err(|error| AuthError::Config(format!("{key} must be valid JSON: {error}")))
        })
        .transpose()
}

fn read_u64(vars: &HashMap<String, String>, key: &str) -> Result<Option<u64>, AuthError> {
    read_string(vars, key)
        .map(|value| {
            value.parse::<u64>().map_err(|error| {
                AuthError::Config(format!(
                    "{key} must be an integer number of seconds: {error}"
                ))
            })
        })
        .transpose()
}

fn read_u32(vars: &HashMap<String, String>, key: &str) -> Result<Option<u32>, AuthError> {
    read_string(vars, key)
        .map(|value| {
            value.parse::<u32>().map_err(|error| {
                AuthError::Config(format!(
                    "{key} must be an integer number of requests per minute: {error}"
                ))
            })
        })
        .transpose()
}

fn read_usize(vars: &HashMap<String, String>, key: &str) -> Result<Option<usize>, AuthError> {
    read_string(vars, key)
        .map(|value| {
            value.parse::<usize>().map_err(|error| {
                AuthError::Config(format!("{key} must be a positive integer: {error}"))
            })
        })
        .transpose()
}

fn read_bool(vars: &HashMap<String, String>, key: &str) -> Result<Option<bool>, AuthError> {
    read_string(vars, key)
        .map(|value| match value.trim().to_ascii_lowercase().as_str() {
            "1" | "true" => Ok(true),
            "0" | "false" => Ok(false),
            other => Err(AuthError::Config(format!(
                "{key} must be `true`, `false`, `1`, or `0`, got `{other}`"
            ))),
        })
        .transpose()
}

#[cfg(test)]
mod tests {

    #[test]
    fn browser_url_follows_the_login_callback() {
        let url = |text: &str| Some(reqwest::Url::parse(text).unwrap());
        let mut config = AuthConfig {
            public_url: url("https://gateway.example/labby/"),
            ..AuthConfig::default()
        };
        config.google.callback_path = super::GOOGLE_CALLBACK_PATH.into();
        let login = |config: &AuthConfig| config.browser_url("/auth/login");
        assert_eq!(
            login(&config),
            url("https://gateway.example/labby/auth/login")
        );
        assert!(!config.browser_uses_another_address());

        config.google.callback_url = url("https://web.example/ui/auth/google/callback");
        assert_eq!(login(&config), url("https://web.example/ui/auth/login"));
        assert!(config.browser_uses_another_address());

        config.google.callback_url = url("https://gateway.example/labby/auth/google/callback");
        assert_eq!(
            login(&config),
            url("https://gateway.example/labby/auth/login")
        );
        assert!(!config.browser_uses_another_address());

        // The Google callback says nothing about another provider's logins.
        config.google.callback_url = url("https://web.example/auth/google/callback");
        config.inbound_provider = Some(InboundProviderKind::Oidc);
        assert_eq!(
            login(&config),
            url("https://gateway.example/labby/auth/login")
        );

        config.public_url = None;
        assert_eq!(login(&config), None);
    }

    #[test]
    fn personal_oauth_return_origins_accept_only_bare_https_origins() {
        use super::canonical_https_origin as origin;
        assert_eq!(
            origin("https://vml.tootie.tv").as_deref(),
            Some("https://vml.tootie.tv")
        );
        assert_eq!(
            origin("https://vml.tootie.tv/").as_deref(),
            Some("https://vml.tootie.tv")
        );
        assert_eq!(
            origin("https://Dev.Manatee-Triceratops.ts.net:5880").as_deref(),
            Some("https://dev.manatee-triceratops.ts.net:5880")
        );
        for rejected in [
            "http://vml.tootie.tv",
            "https://vml.tootie.tv/app",
            "https://vml.tootie.tv/?next=1",
            "https://vml.tootie.tv/#x",
            "https://user@vml.tootie.tv",
            "https://*.tootie.tv",
            "vml.tootie.tv",
        ] {
            assert_eq!(origin(rejected), None, "{rejected}");
        }
    }

    #[test]
    fn personal_oauth_return_allows_only_configured_https_origins() {
        let origins = vec![
            "https://vml.tootie.tv".to_string(),
            "https://dev.manatee-triceratops.ts.net:5880".to_string(),
        ];
        let allowed = |url: &str| super::personal_oauth_return_allowed(&origins, url);
        assert!(allowed("https://vml.tootie.tv/settings?tab=linear"));
        assert!(allowed(
            "https://dev.manatee-triceratops.ts.net:5880/api/linear/callback"
        ));
        for rejected in [
            "http://vml.tootie.tv/",
            "https://vml.tootie.tv.evil.example/",
            "https://evil.example/?u=https://vml.tootie.tv",
            "https://dev.manatee-triceratops.ts.net/",
            "https://dev.manatee-triceratops.ts.net:5881/",
            "https://user:pw@vml.tootie.tv/",
            "https://vml.tootie.tv/#frag",
            "http://127.0.0.1:8080/",
            "vml://callback",
            "not a url",
            "https://vml.tootie.tv/settings?status=ok",
            "https://vml.tootie.tv/settings?x=1&upstream=linear",
            "https://vml.tootie.tv/settings?error_kind=none",
        ] {
            assert!(!allowed(rejected), "{rejected}");
        }
        let long = format!("https://vml.tootie.tv/{}", "a".repeat(2048));
        assert!(!allowed(&long), "return URLs over 2 KiB are refused");
        assert!(!super::personal_oauth_return_allowed(
            &[],
            "https://vml.tootie.tv/"
        ));
    }

    /// Finding 7: the admin list parser and every admin comparison fold
    /// addresses with the one shared normalization, so a non-ASCII address
    /// matches regardless of how the provider or operator cased it.
    #[test]
    fn listed_admin_match_folds_unicode_case_like_the_parser() {
        let admins = super::parse_admin_emails(" Ünal@Example.com , second@example.com ");
        assert_eq!(admins, vec!["ünal@example.com", "second@example.com"]);
        assert!(super::is_listed_admin(&admins, "ÜNAL@example.com"));
        assert!(super::is_listed_admin(&admins, " Ünal@example.com "));
        assert!(super::is_listed_admin(&admins, "SECOND@EXAMPLE.COM"));
        assert!(!super::is_listed_admin(&admins, "unal@example.com"));
        assert_eq!(
            crate::util::normalize_email(" Ünal@Example.com "),
            "ünal@example.com"
        );
    }
    use super::{
        AUTHELIA_CALLBACK_PATH, AuthConfig, AuthConfigBuilder, AuthMode, AuthModeConfig,
        InboundProviderKind, MachineClientConfig,
    };

    #[test]
    #[cfg(feature = "http-axum")]
    fn viewer_domains_reject_invalid_configuration_and_unsupported_providers() {
        let mut config = crate::authorize::tests::test_auth_config();
        for domain in [
            "*.lime-technology.com",
            "@lime-technology.com",
            "lime-technology.com.",
            "localhost",
            "lime-technоlogy.com",
        ] {
            config.viewer_email_domains = vec![domain.into()];
            assert!(config.validate().is_err(), "{domain}");
        }
        config.viewer_email_domains = vec!["lime-technology.com".into()];
        assert!(config.validate().is_ok());
        config.mode = AuthMode::Bearer;
        assert!(config.validate().is_err());
        config.mode = AuthMode::OAuth;
        config.inbound_provider = Some(InboundProviderKind::Authelia);
        assert!(config.validate().is_err());
    }

    #[test]
    fn bearer_mode_preserves_existing_http_token_behavior() {
        let cfg = AuthModeConfig::from_sources(fake_env_with("LAB_AUTH_MODE", "bearer")).unwrap();
        assert!(matches!(cfg.mode, AuthMode::Bearer));
    }

    #[test]
    fn oauth_mode_requires_public_url_and_google_credentials() {
        let err = AuthConfig::from_sources(fake_env_with_many([
            ("LAB_AUTH_MODE", "oauth"),
            ("LAB_GOOGLE_CLIENT_ID", "id"),
        ]))
        .unwrap_err();
        assert!(err.to_string().contains("LAB_PUBLIC_URL"));
    }

    #[test]
    fn oauth_mode_defaults_paths_and_callback() {
        let cfg = AuthConfig::from_sources(fake_env_with_many([
            ("LAB_AUTH_MODE", "oauth"),
            ("LAB_PUBLIC_URL", "https://lab.example.com"),
            ("LAB_GOOGLE_CLIENT_ID", "id"),
            ("LAB_GOOGLE_CLIENT_SECRET", "secret"),
            ("LAB_AUTH_ADMIN_EMAIL", "admin@example.com"),
            ("LAB_TOKEN_ENCRYPTION_KEY", TEST_ENCRYPTION_KEY),
        ]))
        .unwrap();
        assert_eq!(cfg.sqlite_path.file_name().unwrap(), "auth.db");
        assert_eq!(cfg.key_path.file_name().unwrap(), "auth-jwt.pem");
        assert_eq!(cfg.google.callback_path, "/auth/google/callback");
        assert!(!cfg.codex_issuer_compatibility);
    }

    #[test]
    fn oauth_mode_rejects_non_https_public_url_except_loopback() {
        let error = AuthConfig::from_sources(fake_env_with_many([
            ("LAB_AUTH_MODE", "oauth"),
            ("LAB_PUBLIC_URL", "http://auth.example.com"),
            ("LAB_GOOGLE_CLIENT_ID", "id"),
            ("LAB_GOOGLE_CLIENT_SECRET", "secret"),
            ("LAB_AUTH_ADMIN_EMAIL", "admin@example.com"),
            ("LAB_TOKEN_ENCRYPTION_KEY", TEST_ENCRYPTION_KEY),
        ]))
        .unwrap_err();
        assert!(error.to_string().contains("LAB_PUBLIC_URL must use https"));

        for loopback in [
            "http://127.0.0.1:8765",
            "http://[::1]:8765",
            "http://localhost:8765",
        ] {
            AuthConfig::from_sources(fake_env_with_many([
                ("LAB_AUTH_MODE", "oauth"),
                ("LAB_PUBLIC_URL", loopback),
                ("LAB_GOOGLE_CLIENT_ID", "id"),
                ("LAB_GOOGLE_CLIENT_SECRET", "secret"),
                ("LAB_AUTH_ADMIN_EMAIL", "admin@example.com"),
                ("LAB_TOKEN_ENCRYPTION_KEY", TEST_ENCRYPTION_KEY),
            ]))
            .unwrap();
        }

        let config = AuthConfig::from_sources(fake_env_with_many([
            ("LAB_AUTH_MODE", "oauth"),
            ("LAB_PUBLIC_URL", "https://auth.example.com"),
            ("LAB_GOOGLE_CLIENT_ID", "id"),
            ("LAB_GOOGLE_CLIENT_SECRET", "secret"),
            ("LAB_AUTH_ADMIN_EMAIL", "admin@example.com"),
            ("LAB_TOKEN_ENCRYPTION_KEY", TEST_ENCRYPTION_KEY),
        ]))
        .unwrap();
        assert_eq!(config.public_url.unwrap().scheme(), "https");
    }

    #[test]
    fn codex_issuer_compatibility_is_explicit_and_validated() {
        let cfg = AuthConfig::from_sources(fake_env_with_many([(
            "LAB_AUTH_CODEX_ISSUER_COMPATIBILITY",
            "true",
        )]))
        .unwrap();
        assert!(cfg.codex_issuer_compatibility);

        let error = AuthConfig::from_sources(fake_env_with_many([(
            "LAB_AUTH_CODEX_ISSUER_COMPATIBILITY",
            "sometimes",
        )]))
        .unwrap_err();
        assert!(
            error
                .to_string()
                .contains("LAB_AUTH_CODEX_ISSUER_COMPATIBILITY must be")
        );
    }

    #[test]
    fn oauth_extensions_parse_machine_clients_and_enterprise_issuers() {
        let cfg = AuthConfig::from_sources(fake_env_with_many([
            ("LAB_AUTH_MODE", "oauth"),
            ("LAB_PUBLIC_URL", "https://lab.example.com"),
            ("LAB_GOOGLE_CLIENT_ID", "id"),
            ("LAB_GOOGLE_CLIENT_SECRET", "secret"),
            ("LAB_AUTH_ADMIN_EMAIL", "admin@example.com"),
            ("LAB_TOKEN_ENCRYPTION_KEY", TEST_ENCRYPTION_KEY),
            (
                "LAB_AUTH_MACHINE_CLIENTS_JSON",
                r#"[{"client_id":"ci","client_secret":"secret","scopes":["lab"],"resources":["https://lab.example.com/mcp"]}]"#,
            ),
            (
                "LAB_AUTH_ENTERPRISE_ISSUERS_JSON",
                r#"[{"issuer":"https://idp.example.com","jwks_uri":"https://idp.example.com/jwks","allowed_client_ids":["codex"]}]"#,
            ),
        ]))
        .unwrap();
        assert_eq!(cfg.machine_clients[0].client_id, "ci");
        assert_eq!(cfg.enterprise_issuers[0].issuer, "https://idp.example.com");
    }

    #[test]
    fn machine_client_debug_redacts_credentials_and_keys() {
        let client = MachineClientConfig {
            client_id: "ci".to_string(),
            client_secret: Some("super-secret-value".to_string()),
            jwks: Some(serde_json::json!({"keys": [{"k": "private-key-material"}]})),
            scopes: vec!["lab".to_string()],
            resources: vec!["https://lab.example.com/mcp".to_string()],
        };
        let debug = format!("{client:?}");
        assert!(!debug.contains("super-secret-value"));
        assert!(!debug.contains("private-key-material"));
        assert!(debug.contains("<redacted>"));
        assert!(debug.contains("<configured>"));
    }

    #[test]
    fn oauth_mode_requires_admin_email() {
        let err = AuthConfig::from_sources(fake_env_with_many([
            ("LAB_AUTH_MODE", "oauth"),
            ("LAB_PUBLIC_URL", "https://lab.example.com"),
            ("LAB_GOOGLE_CLIENT_ID", "id"),
            ("LAB_GOOGLE_CLIENT_SECRET", "secret"),
        ]))
        .unwrap_err();
        assert!(err.to_string().contains("LAB_AUTH_ADMIN_EMAIL"));
    }

    #[test]
    fn oauth_mode_requires_provider_token_encryption_key() {
        let error = AuthConfig::from_sources(fake_env_with_many([
            ("LAB_AUTH_MODE", "oauth"),
            ("LAB_PUBLIC_URL", "https://lab.example.com"),
            ("LAB_GOOGLE_CLIENT_ID", "id"),
            ("LAB_GOOGLE_CLIENT_SECRET", "secret"),
            ("LAB_AUTH_ADMIN_EMAIL", "admin@example.com"),
        ]))
        .unwrap_err();
        assert!(error.to_string().contains("LAB_TOKEN_ENCRYPTION_KEY"));
        assert!(error.to_string().contains("encrypted at rest"));
    }

    #[test]
    fn admin_email_normalizes_case_and_trims_whitespace() {
        let cfg = AuthConfig::from_sources(fake_env_with_many([
            ("LAB_AUTH_MODE", "oauth"),
            ("LAB_PUBLIC_URL", "https://lab.example.com"),
            ("LAB_GOOGLE_CLIENT_ID", "id"),
            ("LAB_GOOGLE_CLIENT_SECRET", "secret"),
            ("LAB_AUTH_ADMIN_EMAIL", "  Admin@Example.COM  "),
            ("LAB_TOKEN_ENCRYPTION_KEY", TEST_ENCRYPTION_KEY),
        ]))
        .unwrap();
        assert_eq!(cfg.admin_emails, vec!["admin@example.com".to_owned()]);
    }

    #[test]
    fn admin_email_accepts_a_deduplicated_comma_separated_list() {
        let cfg = AuthConfig::from_sources(fake_env_with_many([
            ("LAB_AUTH_MODE", "oauth"),
            ("LAB_PUBLIC_URL", "https://lab.example.com"),
            ("LAB_GOOGLE_CLIENT_ID", "id"),
            ("LAB_GOOGLE_CLIENT_SECRET", "secret"),
            (
                "LAB_AUTH_ADMIN_EMAIL",
                " Owner@Example.com, second@example.com,,OWNER@example.com ",
            ),
            ("LAB_TOKEN_ENCRYPTION_KEY", TEST_ENCRYPTION_KEY),
        ]))
        .unwrap();
        assert_eq!(
            cfg.admin_emails,
            vec![
                "owner@example.com".to_owned(),
                "second@example.com".to_owned()
            ]
        );
        assert!(cfg.is_admin_email("SECOND@example.com"));
        assert!(!cfg.is_admin_email("colleague@example.com"));
        assert!(!cfg.is_admin_email(""));
    }

    #[test]
    fn admin_email_list_rejects_malformed_entries() {
        for raw in [
            "owner@example.com, not-an-email",
            "a@b@example.com",
            "  ,  ",
        ] {
            let error = AuthConfig::from_sources(fake_env_with_many([
                ("LAB_AUTH_MODE", "oauth"),
                ("LAB_PUBLIC_URL", "https://lab.example.com"),
                ("LAB_GOOGLE_CLIENT_ID", "id"),
                ("LAB_GOOGLE_CLIENT_SECRET", "secret"),
                ("LAB_AUTH_ADMIN_EMAIL", raw),
                ("LAB_TOKEN_ENCRYPTION_KEY", TEST_ENCRYPTION_KEY),
            ]))
            .unwrap_err();
            assert!(
                error.to_string().contains("LAB_AUTH_ADMIN_EMAIL"),
                "{raw}: {error}"
            );
        }
    }

    #[test]
    fn oauth_mode_parses_allowed_client_redirect_uris() {
        let cfg = AuthConfig::from_sources(fake_env_with_many([
            ("LAB_AUTH_MODE", "oauth"),
            ("LAB_PUBLIC_URL", "https://lab.example.com"),
            ("LAB_GOOGLE_CLIENT_ID", "id"),
            ("LAB_GOOGLE_CLIENT_SECRET", "secret"),
            ("LAB_AUTH_ADMIN_EMAIL", "admin@example.com"),
            ("LAB_TOKEN_ENCRYPTION_KEY", TEST_ENCRYPTION_KEY),
            (
                "LAB_AUTH_ALLOWED_REDIRECT_URIS",
                "https://callback.example.com/callback/*,https://claude.ai/api/mcp/auth_callback",
            ),
        ]))
        .unwrap();
        assert_eq!(
            cfg.allowed_client_redirect_uris,
            vec![
                "https://callback.example.com/callback/*".to_string(),
                "https://claude.ai/api/mcp/auth_callback".to_string()
            ]
        );
    }

    #[test]
    fn default_config_preserves_lab_brand_for_backward_compat() {
        let cfg = AuthConfig::default();
        assert_eq!(cfg.env_prefix, "LAB");
        assert_eq!(cfg.session_cookie_name, "lab_session");
        assert_eq!(
            cfg.scopes_supported,
            vec![
                "lab:read".to_string(),
                "lab".to_string(),
                "lab:admin".to_string()
            ]
        );
        assert_eq!(cfg.resource_path, "/mcp");
        assert_eq!(cfg.default_scope, "lab:read");
        assert_eq!(
            cfg.static_token_scopes,
            vec!["lab:read".to_string(), "lab:admin".to_string()]
        );
        assert_eq!(cfg.login_path, "/auth/login");
        assert!(!cfg.enable_dynamic_registration);
        assert!(!cfg.disable_static_token_with_oauth);
    }

    #[test]
    fn default_scope_accepts_multiple_supported_scopes_and_rejects_unknown_or_blank() {
        let mut config =
            AuthConfig::from_sources(fake_env_with_many([("LAB_AUTH_MODE", "bearer")])).unwrap();
        config.scopes_supported = vec!["mcp:read".to_string(), "mcp:write".to_string()];
        config.default_scope = "mcp:read mcp:write".to_string();
        config.validate().unwrap();
        config.default_scope = "mcp:read unknown".to_string();
        assert!(config.validate().is_err());
        config.default_scope = "   ".to_string();
        assert!(config.validate().is_err());
    }

    #[test]
    fn builder_env_prefix_resolves_consumer_env_vars() {
        let cfg = AuthConfigBuilder::new()
            .env_prefix("SYSLOG_MCP")
            .session_cookie_name("syslog_session")
            .scopes_supported(vec!["syslog:read".to_string(), "syslog:admin".to_string()])
            .default_scope("syslog:read")
            .static_token_scopes(vec!["syslog:read".to_string(), "syslog:admin".to_string()])
            .disable_static_token_with_oauth(true)
            .build_from_sources(fake_env_with_many([
                ("SYSLOG_MCP_AUTH_MODE", "oauth"),
                ("SYSLOG_MCP_PUBLIC_URL", "https://syslog.example.com"),
                ("SYSLOG_MCP_GOOGLE_CLIENT_ID", "id"),
                ("SYSLOG_MCP_GOOGLE_CLIENT_SECRET", "secret"),
                ("SYSLOG_MCP_AUTH_ADMIN_EMAIL", "admin@example.com"),
                ("SYSLOG_MCP_TOKEN_ENCRYPTION_KEY", TEST_ENCRYPTION_KEY),
            ]))
            .unwrap();
        assert!(matches!(cfg.mode, AuthMode::OAuth));
        assert_eq!(cfg.env_prefix, "SYSLOG_MCP");
        assert_eq!(cfg.session_cookie_name, "syslog_session");
        assert_eq!(cfg.default_scope, "syslog:read");
        assert!(cfg.disable_static_token_with_oauth);
        assert_eq!(
            cfg.scopes_supported,
            vec!["syslog:read".to_string(), "syslog:admin".to_string()]
        );
    }

    #[test]
    fn builder_lab_env_vars_ignored_when_prefix_is_overridden() {
        // Vars use LAB_*; builder is set to SYSLOG_MCP — so AUTH_MODE goes
        // unread, defaults to bearer, and PUBLIC_URL stays None.
        let cfg = AuthConfigBuilder::new()
            .env_prefix("SYSLOG_MCP")
            .build_from_sources(fake_env_with_many([
                ("LAB_AUTH_MODE", "oauth"),
                ("LAB_PUBLIC_URL", "https://lab.example.com"),
                ("LAB_GOOGLE_CLIENT_ID", "id"),
                ("LAB_GOOGLE_CLIENT_SECRET", "secret"),
                ("LAB_AUTH_ADMIN_EMAIL", "admin@example.com"),
            ]))
            .unwrap();
        assert!(matches!(cfg.mode, AuthMode::Bearer));
        assert!(cfg.public_url.is_none());
    }

    #[test]
    fn scopes_supported_env_override_replaces_the_default_vocabulary() {
        // The canonical resource short-circuits protected-route lookup in
        // `validate_scope`, so an MCP client asking for the spec's
        // `mcp:read`/`mcp:write` against the root endpoint could not be
        // accommodated by any config until this override existed.
        let cfg = AuthConfigBuilder::new()
            .build_from_sources(fake_env_with_many([(
                "LAB_AUTH_SCOPES_SUPPORTED",
                "lab:read,lab,lab:admin,mcp:read,mcp:write",
            )]))
            .unwrap();

        assert_eq!(
            cfg.scopes_supported,
            vec![
                "lab:read".to_string(),
                "lab".to_string(),
                "lab:admin".to_string(),
                "mcp:read".to_string(),
                "mcp:write".to_string()
            ]
        );
    }

    #[test]
    fn scopes_supported_defaults_when_env_is_unset() {
        let cfg = AuthConfigBuilder::new()
            .build_from_sources(Vec::<(String, String)>::new())
            .unwrap();

        assert_eq!(
            cfg.scopes_supported,
            vec![
                "lab:read".to_string(),
                "lab".to_string(),
                "lab:admin".to_string()
            ],
            "an unset override must not change the advertised vocabulary"
        );
    }

    #[test]
    fn scopes_supported_override_must_still_contain_the_default_scope() {
        // Dropping the default scope would make every unscoped authorize
        // request fail validation, so this is refused at startup rather than
        // at the first login.
        let err = AuthConfigBuilder::new()
            .build_from_sources(fake_env_with_many([(
                "LAB_AUTH_SCOPES_SUPPORTED",
                "mcp:read,mcp:write",
            )]))
            .unwrap_err();

        assert!(
            err.to_string().contains("default_scope"),
            "expected default_scope validation, got: {err}"
        );
    }

    #[test]
    fn builder_validates_resource_path_starts_with_slash() {
        let err = AuthConfigBuilder::new()
            .resource_path("mcp")
            .build_from_sources(Vec::<(String, String)>::new())
            .unwrap_err();
        assert!(err.to_string().contains("resource_path"));
    }

    #[test]
    fn builder_validates_login_path_starts_with_slash() {
        let err = AuthConfigBuilder::new()
            .login_path("auth/login")
            .build_from_sources(Vec::<(String, String)>::new())
            .unwrap_err();
        assert!(err.to_string().contains("login_path"));
    }

    /// Installed gateways refuse to start when their login's fingerprint
    /// changes, so what goes into it stays byte-for-byte the same.
    #[test]
    fn provider_fingerprints_stay_what_installed_gateways_stored() {
        for (provider, settings, input) in [
            (
                "google",
                &[
                    ("LAB_GOOGLE_CLIENT_ID", "client"),
                    ("LAB_GOOGLE_CLIENT_SECRET", "secret"),
                ][..],
                "google\0https://accounts.google.com\0client\0/auth/google/callback",
            ),
            (
                "authelia",
                &[
                    ("LAB_AUTHELIA_ISSUER_URL", "https://auth.example.com/"),
                    ("LAB_AUTHELIA_CLIENT_ID", "client"),
                    ("LAB_AUTHELIA_CLIENT_SECRET", "secret"),
                ],
                "authelia\0https://auth.example.com\0client\0/auth/oidc/callback",
            ),
            (
                "oidc",
                &[
                    ("LAB_OIDC_ISSUER_URL", "https://login.example.com/"),
                    ("LAB_OIDC_CLIENT_ID", "client"),
                ],
                "oidc\0https://login.example.com\0client\0/login",
            ),
        ] {
            let env = [
                ("LAB_AUTH_MODE", "oauth"),
                ("LAB_AUTH_PROVIDER", provider),
                ("LAB_PUBLIC_URL", "https://lab.example.com"),
                ("LAB_AUTH_ADMIN_EMAIL", "admin@example.com"),
                ("LAB_TOKEN_ENCRYPTION_KEY", TEST_ENCRYPTION_KEY),
            ];
            let env = env.iter().chain(settings).copied();
            let config = AuthConfig::from_sources(env.map(|(k, v)| (k.into(), v.into()))).unwrap();
            assert_eq!(
                config.inbound_provider_fingerprint().unwrap(),
                crate::util::fingerprint(input),
                "{provider}"
            );
        }
    }

    #[test]
    fn linear_requires_a_workspace_uuid_and_explicit_email_policy() {
        let env = [
            ("LAB_AUTH_MODE", "oauth"),
            ("LAB_AUTH_PROVIDER", "linear"),
            ("LAB_PUBLIC_URL", "https://lab.example.com"),
            ("LAB_AUTH_ADMIN_EMAIL", "admin@example.com"),
            ("LAB_TOKEN_ENCRYPTION_KEY", TEST_ENCRYPTION_KEY),
            ("LAB_LINEAR_CLIENT_ID", "linear-client"),
            (
                "LAB_LINEAR_WORKSPACE_ID",
                "2a5332a8-b7a7-465e-aaae-fc59f8e65566",
            ),
        ];
        let config = AuthConfig::from_sources(fake_env_with_many(env)).unwrap();
        assert_eq!(
            config.resolved_inbound_provider().unwrap(),
            InboundProviderKind::Linear
        );
        assert_eq!(
            config
                .inbound_identity_ttl(InboundProviderKind::Linear)
                .as_secs(),
            86_400
        );
        let fingerprint = config.inbound_provider_fingerprint().unwrap();
        // Installed gateways keep their sessions only while this input is
        // byte-for-byte what it was before Linear MCP sign-in existed.
        assert!(config.linear.as_ref().unwrap().mcp.is_none());
        assert_eq!(
            fingerprint,
            crate::util::fingerprint(
                "linear\0https://linear.app\0linear-client:2a5332a8-b7a7-465e-aaae-fc59f8e65566\0/auth/linear/callback"
            )
        );
        let mut missing_workspace = env;
        missing_workspace[6].1 = "not-a-uuid";
        assert!(AuthConfig::from_sources(fake_env_with_many(missing_workspace)).is_err());
        let mut different_workspace = env;
        different_workspace[6].1 = "c71908ed-cbbe-4563-accb-ad5cd0fe26ea";
        assert_ne!(
            fingerprint,
            AuthConfig::from_sources(fake_env_with_many(different_workspace))
                .unwrap()
                .inbound_provider_fingerprint()
                .unwrap()
        );
        let domain_policy = env
            .into_iter()
            .chain([("LAB_AUTH_ALLOWED_EMAIL_DOMAINS", "example.com")]);
        assert!(
            AuthConfig::from_sources(domain_policy.map(|(k, v)| (k.into(), v.into()))).is_err()
        );
    }

    #[test]
    fn oauth_mode_requires_replay_encryption_for_authelia() {
        let error = AuthConfigBuilder::new()
            .build_from_sources(fake_env_with_many([
                ("LAB_AUTH_MODE", "oauth"),
                ("LAB_AUTH_PROVIDER", "authelia"),
                ("LAB_PUBLIC_URL", "https://lab.example.test"),
                ("LAB_AUTH_ADMIN_EMAIL", "admin@example.test"),
                ("LAB_AUTHELIA_ISSUER_URL", "https://auth.example.test"),
                ("LAB_AUTHELIA_CLIENT_ID", "labby"),
                ("LAB_AUTHELIA_CLIENT_SECRET", "do-not-print"),
            ]))
            .unwrap_err();
        assert!(error.to_string().contains("LAB_TOKEN_ENCRYPTION_KEY"));

        let cfg = AuthConfigBuilder::new()
            .build_from_sources(fake_env_with_many([
                ("LAB_AUTH_MODE", "oauth"),
                ("LAB_AUTH_PROVIDER", "authelia"),
                ("LAB_PUBLIC_URL", "https://lab.example.test"),
                ("LAB_AUTH_ADMIN_EMAIL", "admin@example.test"),
                ("LAB_AUTHELIA_ISSUER_URL", "https://auth.example.test"),
                ("LAB_AUTHELIA_CLIENT_ID", "labby"),
                ("LAB_AUTHELIA_CLIENT_SECRET", "do-not-print"),
                ("LAB_TOKEN_ENCRYPTION_KEY", TEST_ENCRYPTION_KEY),
            ]))
            .unwrap();

        assert_eq!(
            cfg.resolved_inbound_provider().unwrap(),
            InboundProviderKind::Authelia
        );
        assert!(cfg.token_encryption_key.is_some());
        assert_eq!(cfg.google.client_id, "");
    }

    #[test]
    fn oauth_mode_rejects_partial_authelia_configuration() {
        let err = AuthConfigBuilder::new()
            .build_from_sources(fake_env_with_many([
                ("LAB_AUTH_MODE", "oauth"),
                ("LAB_AUTH_PROVIDER", "authelia"),
                ("LAB_PUBLIC_URL", "https://lab.example.test"),
                ("LAB_AUTH_ADMIN_EMAIL", "admin@example.test"),
                ("LAB_AUTHELIA_ISSUER_URL", "https://auth.example.test"),
                ("LAB_AUTHELIA_CLIENT_ID", "labby"),
            ]))
            .unwrap_err();

        assert!(err.to_string().contains("AUTHELIA_CLIENT_SECRET"));
    }

    #[test]
    fn oauth_mode_rejects_ambiguous_google_and_authelia_configuration() {
        let err = AuthConfigBuilder::new()
            .build_from_sources(fake_env_with_many([
                ("LAB_AUTH_MODE", "oauth"),
                ("LAB_AUTH_PROVIDER", "authelia"),
                ("LAB_PUBLIC_URL", "https://lab.example.test"),
                ("LAB_AUTH_ADMIN_EMAIL", "admin@example.test"),
                ("LAB_GOOGLE_CLIENT_ID", "google-id"),
                ("LAB_GOOGLE_CLIENT_SECRET", "google-secret"),
                ("LAB_AUTHELIA_ISSUER_URL", "https://auth.example.test"),
                ("LAB_AUTHELIA_CLIENT_ID", "labby"),
                ("LAB_AUTHELIA_CLIENT_SECRET", "authelia-secret"),
            ]))
            .unwrap_err();

        assert!(err.to_string().contains("ambiguous"));
        assert!(!err.to_string().contains("google-secret"));
        assert!(!err.to_string().contains("authelia-secret"));
    }

    #[test]
    fn authelia_private_trust_must_match_issuer_origin() {
        let err = AuthConfigBuilder::new()
            .build_from_sources(fake_env_with_many([
                ("LAB_AUTH_MODE", "oauth"),
                ("LAB_AUTH_PROVIDER", "authelia"),
                ("LAB_PUBLIC_URL", "https://lab.example.test"),
                ("LAB_AUTH_ADMIN_EMAIL", "admin@example.test"),
                ("LAB_AUTHELIA_ISSUER_URL", "https://auth.lan/oidc"),
                ("LAB_AUTHELIA_CLIENT_ID", "labby"),
                ("LAB_AUTHELIA_CLIENT_SECRET", "secret"),
                ("LAB_TOKEN_ENCRYPTION_KEY", TEST_ENCRYPTION_KEY),
                ("LAB_AUTHELIA_TRUSTED_PRIVATE_ORIGIN", "https://other.lan"),
            ]))
            .unwrap_err();

        assert!(err.to_string().contains("exactly match"));
        assert!(!err.to_string().contains("/oidc"));
    }

    #[test]
    fn authelia_issuer_rejects_credentials_query_and_fragment_without_echoing_them() {
        for issuer in [
            "https://user:password@auth.example.test",
            "https://auth.example.test/oidc?token=secret",
            "https://auth.example.test/oidc#secret",
        ] {
            let err = AuthConfigBuilder::new()
                .build_from_sources(vec![
                    ("LAB_AUTH_MODE".to_string(), "oauth".to_string()),
                    ("LAB_AUTH_PROVIDER".to_string(), "authelia".to_string()),
                    (
                        "LAB_PUBLIC_URL".to_string(),
                        "https://lab.example.test".to_string(),
                    ),
                    (
                        "LAB_AUTH_ADMIN_EMAIL".to_string(),
                        "admin@example.test".to_string(),
                    ),
                    ("LAB_AUTHELIA_ISSUER_URL".to_string(), issuer.to_string()),
                    ("LAB_AUTHELIA_CLIENT_ID".to_string(), "labby".to_string()),
                    (
                        "LAB_AUTHELIA_CLIENT_SECRET".to_string(),
                        "client-secret".to_string(),
                    ),
                ])
                .unwrap_err();
            let message = err.to_string();
            assert!(message.contains("AUTHELIA_ISSUER_URL"));
            assert!(!message.contains("password"));
            assert!(!message.contains("token=secret"));
            assert!(!message.contains("#secret"));
            assert!(!message.contains("client-secret"));
        }
    }

    #[test]
    fn selected_inbound_provider_returns_closed_authelia_variant() {
        let cfg = AuthConfigBuilder::new()
            .build_from_sources(fake_env_with_many([
                ("LAB_AUTH_MODE", "oauth"),
                ("LAB_AUTH_PROVIDER", "authelia"),
                ("LAB_PUBLIC_URL", "https://lab.example.test"),
                ("LAB_AUTH_ADMIN_EMAIL", "admin@example.test"),
                ("LAB_AUTHELIA_ISSUER_URL", "https://auth.example.test"),
                ("LAB_AUTHELIA_CLIENT_ID", "labby"),
                ("LAB_AUTHELIA_CLIENT_SECRET", "secret"),
                ("LAB_TOKEN_ENCRYPTION_KEY", TEST_ENCRYPTION_KEY),
            ]))
            .unwrap();

        assert!(matches!(
            cfg.selected_inbound_provider().unwrap(),
            crate::oauth_provider::InboundProvider::Authelia(_)
        ));
    }

    #[test]
    fn explicit_google_uses_fixed_callback_while_legacy_override_remains_compatible() {
        let common = [
            ("LAB_AUTH_MODE", "oauth"),
            ("LAB_PUBLIC_URL", "https://lab.example.test"),
            ("LAB_AUTH_ADMIN_EMAIL", "admin@example.test"),
            ("LAB_GOOGLE_CLIENT_ID", "google-id"),
            ("LAB_GOOGLE_CLIENT_SECRET", "google-secret"),
            ("LAB_GOOGLE_CALLBACK_PATH", "/legacy/google/callback"),
            ("LAB_TOKEN_ENCRYPTION_KEY", TEST_ENCRYPTION_KEY),
        ];
        let legacy = AuthConfigBuilder::new()
            .build_from_sources(fake_env_with_many(common))
            .unwrap();
        assert_eq!(legacy.google.callback_path, "/legacy/google/callback");

        let mut explicit = fake_env_with_many(common);
        explicit.push(("LAB_AUTH_PROVIDER".to_string(), "google".to_string()));
        let err = AuthConfigBuilder::new()
            .build_from_sources(explicit)
            .unwrap_err();
        assert!(err.to_string().contains("/auth/google/callback"));
    }

    #[test]
    fn provider_callback_cannot_collide_with_a_reserved_local_route() {
        let err = AuthConfigBuilder::new()
            .login_path(AUTHELIA_CALLBACK_PATH)
            .build_from_sources(fake_env_with_many([
                ("LAB_AUTH_MODE", "oauth"),
                ("LAB_AUTH_PROVIDER", "authelia"),
                ("LAB_PUBLIC_URL", "https://lab.example.test"),
                ("LAB_AUTH_ADMIN_EMAIL", "admin@example.test"),
                ("LAB_AUTHELIA_ISSUER_URL", "https://auth.example.test"),
                ("LAB_AUTHELIA_CLIENT_ID", "labby"),
                ("LAB_AUTHELIA_CLIENT_SECRET", "secret"),
            ]))
            .unwrap_err();
        assert!(err.to_string().contains("collides"));
    }

    fn fake_env_with(key: &'static str, value: &'static str) -> Vec<(String, String)> {
        vec![(key.to_string(), value.to_string())]
    }

    const TEST_ENCRYPTION_KEY: &str =
        "000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f";

    fn fake_env_with_many<const N: usize>(
        pairs: [(&'static str, &'static str); N],
    ) -> Vec<(String, String)> {
        pairs
            .into_iter()
            .map(|(key, value)| (key.to_string(), value.to_string()))
            .collect()
    }
}

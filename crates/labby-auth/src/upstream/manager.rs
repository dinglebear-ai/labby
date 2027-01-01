//! Upstream OAuth lifecycle manager.
//!
//! `UpstreamOauthManager` orchestrates the full outbound `authorization_code` + PKCE
//! flow for one configured upstream MCP server.  It is per-upstream (constructed once
//! per `UpstreamConfig` that has an `oauth` block) and is `Clone` / `Send + Sync`.
//!
//! ## Subject
//!
//! All public methods take a `subject: &str` identifying the lab user initiating the
//! flow.  Credentials are stored and refreshed independently per `(upstream, subject)`.
//!
//! ## Two-phase authorization
//!
//! ```text
//! begin_authorization(subject)
//!   ↓  generates PKCE + CSRF, stores state in SQLite, returns redirect URL
//! browser → AS → callback
//!   ↓
//! complete_authorization_callback(subject, code, csrf)
//!   ↓  exchanges code, stores encrypted tokens in SQLite
//! build_auth_client(subject)
//!   ↓  loads stored credentials, proactively refreshes if stale
//! AuthClient<reqwest::Client>  → used by UpstreamPool for MCP calls
//! ```
//!
//! ## AS metadata caching
//!
//! Authorization server metadata is fetched once per upstream (not per-subject) and
//! cached to avoid an HTTP round-trip on every `build_auth_client` call.

use std::sync::{Arc, OnceLock};

use labby_runtime::gateway_config::{
    UpstreamConfig, UpstreamOauthCredentialSource, UpstreamOauthRegistration,
};
use rmcp::transport::auth::{AuthorizationMetadata, OAuthClientConfig};
use rmcp::transport::streamable_http_client::StreamableHttpClient;
use rmcp::transport::{AuthClient, AuthorizationManager};
use rmcp_client as rmcp;
use serde::Deserialize;
use serde::de::DeserializeOwned;
use tokio::sync::RwLock;
use tracing::info;

use crate::dpop::ProofKey;
use crate::google::GoogleProvider;
use crate::sqlite::SqliteStore;
use crate::sqlite::dpop::DpopBoundStep;
use crate::types::UpstreamOauthCredentialRow;
use crate::upstream::encryption::EncryptionKey;
use crate::upstream::google_store::GoogleProviderCredentialStore;
use crate::upstream::http_client::{
    TrustedOriginOAuthHttpClient, authorization_manager_for_upstream,
    authorization_manager_with_client,
};
use crate::upstream::refresh::{RefreshFailureCache, RefreshLocks};
use crate::upstream::store::{STATE_TTL_SECS, SqliteCredentialStore, SqliteStateStore};
mod callback_store;
mod discovery;
pub use callback_store::{CredentialSaveFence, CredentialSaveValidation};
#[path = "machine_grants.rs"]
mod machine_grants;

/// Issuer that `google_provider` credential sources must authorize against.
const GOOGLE_PROVIDER_ISSUER: &str = "https://accounts.google.com";

static SHARED_GOOGLE_REFRESH_FLIGHTS: OnceLock<Arc<RefreshLocks>> = OnceLock::new();

use discovery::{
    DynamicClientRegistrationUse, bound_authorization_url, configured_endpoint_origin_matches,
    extract_state_param, google_offline_access_url, takes_labby_proofs, url_origin,
};
#[cfg(test)]
use discovery::{
    ProtectedResourceMetadata, authorization_metadata_candidates, bounded_authorization_servers,
};
pub use discovery::{discover_published_metadata, published_resource};

use crate::upstream::types::{
    BeginAuthorization, GoogleCredentialBrokerStatus, OAuthEgressKind, OauthError,
};

#[path = "scope_upgrade.rs"]
mod scope_upgrade;
pub use scope_upgrade::{
    OauthScopeChallengeHandler, ScopeChallengeTransfer, required_scope_from_challenge,
};

const TOKEN_EXPIRY_WARNING_SECS: i64 = 300;
const PROACTIVE_REFRESH_WINDOW_SECS: i64 = 30;
const MAX_AUTHORIZATION_SERVERS: usize = 8;
const OAUTH_METADATA_DISCOVERY_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(45);

fn bounded_scope_label(scopes: &[String]) -> String {
    let scope_id = crate::util::fingerprint(&scopes.join(" "));
    format!("count={};id={scope_id}", scopes.len())
}

#[derive(Clone, Copy)]
enum AuthClientTransport {
    Default,
    Supplied,
}

impl AuthClientTransport {
    const fn suffix(self) -> &'static str {
        match self {
            Self::Default => "",
            Self::Supplied => " (with_client)",
        }
    }
}

/// Synchronous notification after a rejected credential generation is removed.
/// `Some` contains the actual shared Google subject; dedicated credentials use
/// `None`. The handler must not block or acquire the gateway lifecycle writer.
pub type OauthRefreshRejectionHandler = Arc<dyn Fn(Option<String>) + Send + Sync>;

#[derive(Clone)]
pub(crate) struct GrantPublicationPolicy {
    pub(crate) barrier: Arc<RwLock<()>>,
    pub(crate) epoch: crate::upstream::cache::OAuthLifecycleEpoch,
}

/// Upstream OAuth manager for a single upstream MCP server.
///
/// Cheap to clone — all mutable state is behind `Arc`.
#[derive(Clone)]
pub struct UpstreamOauthManager {
    sqlite: SqliteStore,
    key: EncryptionKey,
    upstream: UpstreamConfig,
    redirect_uri: Arc<String>,
    locks: Arc<RefreshLocks>,
    /// Tracks recent refresh failures so a known-dead credential fails fast
    /// instead of hitting the authorization server on every request.
    refresh_failures: Arc<RefreshFailureCache>,
    /// Cached AS metadata (fetched once per upstream, shared across subjects).
    metadata_cache: Arc<RwLock<Option<AuthorizationMetadata>>>,
    refresh_rejection_handler: Option<OauthRefreshRejectionHandler>,
    grant_publication_policy: Option<GrantPublicationPolicy>,
    scope_challenges: Arc<scope_upgrade::ScopeUpgradeChallenges>,
}

fn verify_team_metadata(
    expected: &url::Url,
    metadata: &AuthorizationMetadata,
) -> Result<(), OauthError> {
    let issuer_matches = metadata
        .issuer
        .as_deref()
        .and_then(|issuer| url::Url::parse(issuer).ok())
        .as_ref()
        == Some(expected);
    let valid_endpoint = |value: &str| {
        url::Url::parse(value).is_ok_and(|url| {
            url.origin() == expected.origin()
                && url.username().is_empty()
                && url.password().is_none()
                && url.fragment().is_none()
        })
    };
    if !issuer_matches
        || !valid_endpoint(&metadata.authorization_endpoint)
        || !valid_endpoint(&metadata.token_endpoint)
        || metadata
            .registration_endpoint
            .as_deref()
            .is_some_and(|endpoint| !valid_endpoint(endpoint))
    {
        return Err(OauthError::IssuerMismatch(
            "verified team MCP metadata does not match the exact trusted issuer and origin".into(),
        ));
    }
    Ok(())
}

impl UpstreamOauthManager {
    /// Create a new manager for `upstream`.
    ///
    /// `redirect_uri` is the absolute URL of the OAuth callback endpoint that will
    /// receive the authorization code (e.g.
    /// `https://lab.example/v1/upstream-oauth/{name}/callback`).
    pub fn new(
        sqlite: SqliteStore,
        key: EncryptionKey,
        upstream: UpstreamConfig,
        redirect_uri: String,
    ) -> Self {
        Self {
            sqlite,
            key,
            upstream,
            redirect_uri: Arc::new(redirect_uri),
            locks: Arc::new(RefreshLocks::new()),
            refresh_failures: Arc::new(RefreshFailureCache::new()),
            metadata_cache: Arc::new(RwLock::new(None)),
            refresh_rejection_handler: None,
            grant_publication_policy: None,
            scope_challenges: Arc::new(scope_upgrade::ScopeUpgradeChallenges::default()),
        }
    }

    /// Bind unattended grant publication to the caller's existing credential lifecycle.
    #[must_use]
    pub fn with_grant_publication_policy(
        mut self,
        barrier: Arc<RwLock<()>>,
        epoch: crate::upstream::cache::OAuthLifecycleEpoch,
    ) -> Self {
        self.grant_publication_policy = Some(GrantPublicationPolicy { barrier, epoch });
        self
    }

    /// The same manager, asking for SCOPES in place of the upstream's own.
    #[must_use]
    pub fn with_scopes(mut self, scopes: Vec<String>) -> Self {
        if let Some(oauth) = self.upstream.oauth.as_mut() {
            oauth.scopes = Some(scopes);
        }
        self
    }

    /// Install a non-blocking notification for a successful refresh rejection CAS.
    #[must_use]
    pub fn with_refresh_rejection_handler(mut self, handler: OauthRefreshRejectionHandler) -> Self {
        self.refresh_rejection_handler = Some(handler);
        self
    }

    /// Resolve the actual shared Google subject selected for this upstream.
    /// Dedicated credentials and a missing shared credential return `None`.
    pub async fn google_provider_subject(&self) -> Result<Option<String>, OauthError> {
        if !self.oauth_config()?.credential.is_google_provider() {
            return Ok(None);
        }
        Ok(self
            .google_credential_store(vec![])?
            .credential_row()
            .await?
            .map(|row| row.subject))
    }

    /// Resolve sibling membership with one metadata read for this store.
    /// Managers backed by a different store retain their own authority lookup.
    pub(super) async fn google_provider_subjects_for(
        &self,
        managers: &[Self],
    ) -> Result<Vec<Result<Option<String>, OauthError>>, OauthError> {
        let selectors = managers
            .iter()
            .map(|manager| {
                manager
                    .upstream
                    .oauth
                    .as_ref()
                    .and_then(|oauth| oauth.credential.account())
                    .map(ToOwned::to_owned)
            })
            .collect();
        let memberships = self
            .sqlite
            .google_provider_subject_memberships(selectors)
            .await
            .map_err(|error| OauthError::Internal(error.to_string()))?;
        let mut resolved = Vec::with_capacity(managers.len());
        for (manager, membership) in managers.iter().zip(memberships) {
            if !manager
                .upstream
                .oauth
                .as_ref()
                .is_some_and(|oauth| oauth.credential.is_google_provider())
            {
                resolved.push(Ok(None));
            } else if !self.sqlite.shares_google_provider_store(&manager.sqlite) {
                resolved.push(manager.google_provider_subject().await);
            } else {
                // Preserve registration/provider configuration checks, while
                // leaving unrelated encrypted token bundles unopened.
                resolved.push(manager.google_credential_store(vec![]).and_then(|_| {
                    membership.map_err(|error| match error {
                        crate::error::AuthError::Config(message) => {
                            OauthError::AccountAmbiguous(message)
                        }
                        other => OauthError::Internal(other.to_string()),
                    })
                }));
            }
        }
        Ok(resolved)
    }

    /// Return the `UpstreamConfig` this manager was constructed with.
    ///
    /// Used to persist transient (probe-created) managers back into the gateway
    /// LabConfig when authorization completes for the first time.
    pub fn upstream_config(&self) -> &UpstreamConfig {
        &self.upstream
    }

    /// Whether `config` names the OAuth authority this manager was built for.
    ///
    /// The authority is the upstream name (credential and state key), its URL
    /// (protected resource and metadata discovery origin), and its `oauth`
    /// settings (mode, registration, scopes, credential source, endpoint
    /// origins). The manager reads no other `UpstreamConfig` field, so edits
    /// such as `enabled`, exposure filters, proxy toggles, headers, or
    /// `bearer_token_env` leave the authority unchanged.
    ///
    /// Gateway reload replaces a manager exactly when this returns false, and
    /// connect-time scope binding refuses a config for which it returns false.
    /// Both must use this predicate: if they diverge, a retained manager is
    /// refused at connect and discovery fails until the daemon restarts.
    #[must_use]
    pub fn serves_oauth_authority(&self, config: &UpstreamConfig) -> bool {
        self.upstream.name == config.name
            && self.upstream.url == config.url
            && self.upstream.oauth == config.oauth
    }

    #[must_use]
    pub fn credential_source_label(&self) -> &'static str {
        match self.upstream.oauth.as_ref().map(|oauth| &oauth.credential) {
            Some(UpstreamOauthCredentialSource::GoogleProvider { .. }) => "google_provider",
            _ => "dedicated",
        }
    }

    pub async fn google_credential_broker_status(
        &self,
    ) -> Result<Option<GoogleCredentialBrokerStatus>, OauthError> {
        let Some(oauth) = self.upstream.oauth.as_ref() else {
            return Ok(None);
        };
        let UpstreamOauthCredentialSource::GoogleProvider { account } = &oauth.credential else {
            return Ok(None);
        };
        let required_scopes = self.effective_scopes()?;
        let store = self.google_credential_store(required_scopes.clone())?;
        let row = store.credential_row().await?;
        let granted_scopes = row
            .as_ref()
            .map(|row| row.granted_scopes.clone())
            .unwrap_or_default();
        let missing_scopes =
            crate::upstream::google_store::missing_scopes(&required_scopes, &granted_scopes);
        Ok(Some(GoogleCredentialBrokerStatus {
            account_selector_configured: account
                .as_deref()
                .is_some_and(|selector| !selector.trim().is_empty()),
            provider_generation: row.as_ref().map(|row| row.generation),
            client_bound: row.as_ref().is_some_and(|row| {
                !row.client_id.is_empty()
                    && self
                        .oauth_config()
                        .ok()
                        .map(|config| match &config.registration {
                            UpstreamOauthRegistration::Preregistered { client_id, .. } => {
                                client_id == &row.client_id
                            }
                            UpstreamOauthRegistration::Dynamic
                            | UpstreamOauthRegistration::ClientMetadataDocument { .. } => false,
                        })
                        .unwrap_or(false)
            }),
            required_scopes,
            granted_scopes,
            missing_scopes,
        }))
    }

    /// Return `true` if persisted credentials exist for `subject`.
    ///
    /// Does not check whether the credentials are still valid.
    #[allow(dead_code)]
    pub async fn has_credentials(&self, subject: &str) -> Result<bool, OauthError> {
        if self.oauth_config()?.credential.is_google_provider() {
            return self
                .google_credential_store(self.effective_scopes()?)?
                .credential_row()
                .await
                .map(|row| row.is_some());
        }
        self.sqlite
            .find_upstream_oauth_credentials(&self.upstream.name, subject)
            .await
            .map(|opt| opt.is_some())
            .map_err(OauthError::Storage)
    }

    /// Begin the authorization flow.
    ///
    /// Discovers (or uses cached) AS metadata, registers or configures the OAuth
    /// client, generates a PKCE challenge, saves the pending state to SQLite, and
    /// returns the authorization URL to redirect the operator's browser to.
    ///
    /// Enforces S256 PKCE — returns `OauthError::UnsupportedMethod` if the AS does
    /// not advertise S256 in `code_challenge_methods_supported`.
    pub async fn begin_authorization(
        &self,
        subject: &str,
    ) -> Result<BeginAuthorization, OauthError> {
        if self.is_unattended() {
            return Err(OauthError::UnsupportedMethod(
                "this OAuth mode obtains unattended grants; browser authorization is not supported"
                    .into(),
            ));
        }
        let started = std::time::Instant::now();
        let mut scopes_owned = self.effective_scopes()?;
        let select_initial_scopes = scopes_owned.is_empty();
        if self.oauth_config()?.credential.is_google_provider() {
            self.google_credential_store(scopes_owned.clone())?
                .authorization_preflight()
                .await?;
        }
        let upstream_url = self.upstream_url()?;

        let mut manager = authorization_manager_for_upstream(upstream_url.as_str())
            .await
            .map_err(|e| {
                tracing::warn!(
                    upstream = %self.upstream.name,
                    subject_id = %crate::util::fingerprint(subject),
                    kind = e.kind(),
                    error = %e,
                    "upstream oauth: failed to create authorization manager"
                );
                e
            })?;
        self.pin_google_provider_issuer(&mut manager)?;
        self.trust_configured_endpoint_origins(&mut manager)?;

        drop(self.install_credential_store(&mut manager, subject, scopes_owned.clone())?);
        let state_store = SqliteStateStore::new(self.sqlite.clone(), &self.upstream.name, subject);
        manager.set_state_store(state_store);

        let metadata = self
            .get_or_discover_metadata(&mut manager, select_initial_scopes)
            .await
            .map_err(|e| {
                tracing::warn!(
                    upstream = %self.upstream.name,
                    subject_id = %crate::util::fingerprint(subject),
                    kind = e.kind(),
                    error = %e,
                    "upstream oauth: AS metadata discovery failed"
                );
                e
            })?;

        info!(
            upstream = %self.upstream.name,
            subject_id = %crate::util::fingerprint(subject),
            issuer = metadata.issuer.as_deref().unwrap_or("<none>"),
            "upstream oauth: AS metadata ready"
        );

        Self::verify_s256(&metadata.code_challenge_methods_supported).inspect_err(|e| {
            tracing::warn!(
                upstream = %self.upstream.name,
                subject_id = %crate::util::fingerprint(subject),
                kind = e.kind(),
                "upstream oauth: S256 PKCE verification failed"
            );
        })?;
        let grant_key = Box::pin(self.new_grant_key(&metadata, subject)).await;
        manager.set_metadata(metadata);
        if select_initial_scopes {
            scopes_owned = manager.select_initial_scopes(&[]).await;
        }
        let scopes: Vec<&str> = scopes_owned.iter().map(String::as_str).collect();

        let client_cfg = self
            .resolve_client_config(
                &mut manager,
                subject,
                &scopes,
                DynamicClientRegistrationUse::BeginAuthorization,
            )
            .await
            .map_err(|e| {
                tracing::warn!(
                    upstream = %self.upstream.name,
                    subject_id = %crate::util::fingerprint(subject),
                    kind = e.kind(),
                    error = %e,
                    "upstream oauth: client config resolution failed"
                );
                e
            })?;

        manager.configure_client(client_cfg).map_err(|e| {
            let error = map_configure_client_error(e);
            tracing::warn!(
                upstream = %self.upstream.name,
                subject_id = %crate::util::fingerprint(subject),
                kind = error.kind(),
                error = %error,
                "upstream oauth: client configuration failed"
            );
            error
        })?;

        let authorization_url = self
            .authorization_url_with_scope_challenge(&manager, subject, &scopes)
            .await?;
        let authorization_url = google_offline_access_url(&authorization_url)?;
        let authorization_url = match &grant_key {
            Some(key) => bound_authorization_url(&authorization_url, key)?,
            None => authorization_url,
        };

        let csrf = extract_state_param(&authorization_url).ok_or_else(|| {
            tracing::warn!(
                upstream = %self.upstream.name,
                subject_id = %crate::util::fingerprint(subject),
                kind = "internal_error",
                "upstream oauth: authorization URL missing state parameter"
            );
            OauthError::Internal("authorization url missing required state parameter".to_string())
        })?;
        if let Some(key) = &grant_key {
            // The callback follows this, not a second look at the server.
            self.sqlite
                .bind_dpop_step(
                    DpopBoundStep::Upstream(&csrf),
                    &key.thumbprint(),
                    now_unix()?.saturating_add(STATE_TTL_SECS),
                )
                .await
                .map_err(OauthError::Storage)?;
        }

        info!(
            upstream = %self.upstream.name,
            subject_id = %crate::util::fingerprint(subject),
            elapsed_ms = started.elapsed().as_millis(),
            "upstream oauth: authorization started"
        );

        Ok(BeginAuthorization { authorization_url })
    }

    /// Complete the authorization callback.
    ///
    /// Exchanges the authorization code for tokens and persists the encrypted
    /// credentials. Completion is reconstructed from persisted PKCE state rather
    /// than an in-memory pending map, so callbacks remain valid across restarts.
    pub async fn complete_authorization_callback(
        &self,
        subject: &str,
        code: &str,
        csrf_token: &str,
    ) -> Result<(), OauthError> {
        self.complete_authorization_callback_with_issuer(subject, code, csrf_token, None)
            .await
    }

    pub async fn complete_authorization_callback_with_issuer(
        &self,
        subject: &str,
        code: &str,
        csrf_token: &str,
        issuer: Option<&str>,
    ) -> Result<(), OauthError> {
        self.complete_authorization_callback_with_fence(subject, code, csrf_token, issuer, None)
            .await
    }

    /// Fence replacement after state/code and store-specific identity validation.
    pub async fn complete_authorization_callback_with_fence(
        &self,
        subject: &str,
        code: &str,
        csrf_token: &str,
        issuer: Option<&str>,
        fence: Option<CredentialSaveFence>,
    ) -> Result<(), OauthError> {
        let started = std::time::Instant::now();

        let (mut auth_manager, google_store) = self
            .configured_authorization_manager(
                subject,
                DynamicClientRegistrationUse::CompleteAuthorization,
                None,
                Some(csrf_token),
            )
            .await
            .map_err(|e| {
                tracing::warn!(
                    upstream = %self.upstream.name,
                    subject_id = %crate::util::fingerprint(subject),
                    kind = e.kind(),
                    error = %e,
                    "upstream oauth: failed to build configured authorization manager for token exchange"
                );
                e
            })?;

        if let Some(store) = &google_store {
            store
                .observe_authorization_fence_epoch()
                .await
                .map_err(|e| {
                    let mapped = map_auth_error(e);
                    tracing::error!(
                        upstream = %self.upstream.name,
                        subject_id = %crate::util::fingerprint(subject),
                        kind = mapped.kind(),
                        elapsed_ms = started.elapsed().as_millis(),
                        "upstream oauth: failed to read Google revocation epoch before token exchange"
                    );
                    mapped
                })?;
        }
        if let Some(fence) = fence {
            match google_store {
                Some(inner) => auth_manager.set_credential_store(inner.with_callback_fence(fence)),
                None => auth_manager.set_credential_store(callback_store::FencedCredentialStore {
                    inner: SqliteCredentialStore::new(
                        self.sqlite.clone(),
                        self.key.clone(),
                        &self.upstream.name,
                        subject,
                    ),
                    fence,
                }),
            }
        }
        auth_manager
            .exchange_code_for_token_with_issuer(code, csrf_token, issuer)
            .await
            .map_err(|e| {
                let mapped = match e {
                    // The saved sign-in is from before an update, or the server
                    // changed its addresses meanwhile. rmcp's text is for the
                    // developer of a client, so it goes to the log.
                    rmcp::transport::AuthError::AuthorizationFailed(reason) => {
                        tracing::warn!(
                            upstream = %self.upstream.name,
                            reason = %reason,
                            "upstream oauth: saved sign-in cannot be finished"
                        );
                        OauthError::StateInvalid(
                            "this sign-in can no longer be finished; start it again".to_string(),
                        )
                    }
                    e => map_auth_error(e),
                };
                tracing::warn!(
                    upstream = %self.upstream.name,
                    subject_id = %crate::util::fingerprint(subject),
                    kind = mapped.kind(),
                    elapsed_ms = started.elapsed().as_millis(),
                    "upstream oauth: token exchange failed"
                );
                mapped
            })?;

        info!(
            upstream = %self.upstream.name,
            subject_id = %crate::util::fingerprint(subject),
            elapsed_ms = started.elapsed().as_millis(),
            "upstream oauth: authorization completed, tokens stored"
        );

        // The sign-in is done; a binding left behind would only expire later.
        if let Err(error) = self
            .sqlite
            .forget_dpop_step(DpopBoundStep::Upstream(csrf_token))
            .await
        {
            tracing::debug!(%error, "could not drop the key binding of a finished sign-in");
        }

        // A fresh grant supersedes whatever was failing before -- don't make
        // the caller wait out the circuit-breaker cooldown after fixing it.
        self.refresh_failures.clear(&self.upstream.name, subject);
        // The SDK retains the actual grant, including RFC 6749 requested-scope
        // fallback when the token response omits its scope field.
        let granted_scopes = auth_manager.get_current_scopes().await;
        self.clear_completed_scope_challenge(subject, csrf_token, &granted_scopes);

        Ok(())
    }

    /// Explicitly revoke the central Google provider credential selected by this upstream.
    ///
    /// This is intentionally separate from per-upstream `clear_credentials`: one
    /// provider credential can authorize several Google MCP servers and inbound Labby
    /// grants, so removal must be an explicit destructive action.
    pub async fn revoke_shared_google_credential(
        &self,
    ) -> Result<crate::types::GoogleProviderInvalidation, OauthError> {
        let oauth = self.oauth_config()?;
        let UpstreamOauthCredentialSource::GoogleProvider { account } = &oauth.credential else {
            return Err(OauthError::SharedCredentialProtected(
                "upstream does not use the central Google provider credential".to_string(),
            ));
        };
        let lock = self.acquire_refresh_lock("<explicit-revoke>").await?;
        let _guard = lock.lock().await;
        let invalidation = self
            .sqlite
            .revoke_google_provider_credential(account.as_deref())
            .await
            .map_err(OauthError::Storage)?;
        tracing::info!(
            upstream = %self.upstream.name,
            invalidated = invalidation.invalidated,
            revoked_refresh_tokens = invalidation.revoked_refresh_tokens,
            revoked_authorization_codes = invalidation.revoked_authorization_codes,
            "central Google provider credential explicitly revoked"
        );
        Ok(invalidation)
    }

    /// Delete all stored credentials for `subject` and evict any cached state.
    pub async fn clear_credentials(&self, subject: &str) -> Result<(), OauthError> {
        if self.oauth_config()?.credential.is_google_provider() {
            return Err(OauthError::SharedCredentialProtected(
                "use the explicit Google provider revoke action; per-upstream clear cannot remove a shared credential"
                    .to_string(),
            ));
        }
        self.refresh_failures.clear(&self.upstream.name, subject);
        self.sqlite
            .clear_upstream_oauth_identity(&self.upstream.name, subject)
            .await
            .map_err(|e| {
                tracing::warn!(
                    upstream = %self.upstream.name,
                    subject_id = %crate::util::fingerprint(subject),
                    kind = "internal_error",
                    error = %e,
                    "upstream oauth: failed to atomically clear credentials and dynamic registration"
                );
                OauthError::Storage(e)
            })?;

        info!(
            upstream = %self.upstream.name,
            subject_id = %crate::util::fingerprint(subject),
            "upstream oauth: credentials and dynamic registration cleared"
        );

        Ok(())
    }

    /// Return an `AuthClient` ready for use, proactively refreshing if near expiry.
    ///
    /// Creates a fresh `AuthorizationManager` backed by stored credentials.  Uses
    /// cached AS metadata to avoid an extra HTTP round-trip.
    ///
    /// Returns `OauthError::NeedsReauth` when no credentials are stored or the
    /// refresh token has been revoked.
    pub async fn build_auth_client(
        &self,
        subject: &str,
    ) -> Result<AuthClient<reqwest::Client>, OauthError> {
        let manager = self
            .prepare_stored_authorization_manager(subject, AuthClientTransport::Default, None)
            .await?;
        Ok(AuthClient::new(reqwest::Client::new(), manager))
    }

    /// Build an `AuthClient<C>` wrapping the supplied HTTP client (P-H4).
    ///
    /// Identical to `build_auth_client` except the caller provides the HTTP
    /// transport, enabling `BodyCappedHttpClient` or any other
    /// `StreamableHttpClient` to be used on the OAuth path.  The resulting
    /// client is NOT cached — callers that need caching must do so themselves.
    pub async fn build_auth_client_with<C>(
        &self,
        subject: &str,
        http_client: C,
    ) -> Result<AuthClient<C>, OauthError>
    where
        C: StreamableHttpClient,
    {
        let manager = self
            .prepare_stored_authorization_manager(subject, AuthClientTransport::Supplied, None)
            .await?;
        Ok(AuthClient::new(http_client, manager))
    }

    fn require_team_credential_config(&self) -> Result<(), OauthError> {
        if self.is_unattended()
            || self.oauth_config()?.credential.is_google_provider()
            || self.oauth_config()?.registration != UpstreamOauthRegistration::Dynamic
        {
            return Err(OauthError::NeedsReauth(
                "Verified team MCP sign-in requires dynamic registration and a dedicated user OAuth credential".into(),
            ));
        }
        Ok(())
    }

    /// Prepare the canonical stored-credential authorization manager shared by
    /// every HTTP transport wrapper.
    async fn prepare_stored_authorization_manager(
        &self,
        subject: &str,
        transport: AuthClientTransport,
        expected_issuer: Option<&url::Url>,
    ) -> Result<AuthorizationManager, OauthError> {
        if expected_issuer.is_some() {
            self.require_team_credential_config()?;
        }
        if self.is_unattended() {
            return self.unattended_authorization_manager(subject).await;
        }
        let started = std::time::Instant::now();
        self.preflight_shared_google_credential().await?;

        let (mut manager, google_store) = self
            .configured_authorization_manager(
                subject,
                DynamicClientRegistrationUse::StoredCredentials,
                expected_issuer,
                None,
            )
            .await
            .inspect_err(|e| {
                tracing::warn!(
                    upstream = %self.upstream.name,
                    provider = %self.oauth_provider_label(),
                    subject_id = %crate::util::fingerprint(subject),
                    scope = %self.oauth_scope_label(),
                    kind = e.kind(),
                    elapsed_ms = started.elapsed().as_millis(),
                    fallback = "reauthorization_required",
                    "upstream oauth: failed to build auth client manager{}",
                    transport.suffix()
                );
            })?;
        let initialized = manager.initialize_from_store().await.map_err(|e| {
            tracing::warn!(
                upstream = %self.upstream.name,
                provider = %self.oauth_provider_label(),
                subject_id = %crate::util::fingerprint(subject),
                scope = %self.oauth_scope_label(),
                kind = "internal_error",
                elapsed_ms = started.elapsed().as_millis(),
                fallback = "reauthorization_required",
                "upstream oauth: failed to initialize auth client from credential store{}",
                transport.suffix()
            );
            OauthError::Internal(format!("initialize from store: {e}"))
        })?;

        if !initialized {
            tracing::warn!(
                upstream = %self.upstream.name,
                provider = %self.oauth_provider_label(),
                subject_id = %crate::util::fingerprint(subject),
                scope = %self.oauth_scope_label(),
                kind = "oauth_needs_reauth",
                elapsed_ms = started.elapsed().as_millis(),
                fallback = "reauthorization_required",
                "upstream oauth: no stored credentials for auth client{}",
                transport.suffix()
            );
            return Err(OauthError::NeedsReauth(missing_identity_message(
                &self.upstream.name,
                subject,
                "stored credentials",
            )));
        }

        self.reconfigure_client_after_store_init(&mut manager, subject)
            .await?;

        let credential_row = self.credential_row(subject).await?;
        let refresh_state = credential_row
            .as_ref()
            .and_then(|row| TokenRefreshState::from_row(row, now_unix().ok()?));
        let refresh_due = refresh_state
            .as_ref()
            .is_some_and(TokenRefreshState::refresh_due);
        if let Some(state) = refresh_state.as_ref() {
            self.log_expiring_token(subject, state, started.elapsed().as_millis());
            self.log_refresh_attempt(subject, state, started.elapsed().as_millis());
        }

        if refresh_due
            && let Some(recent_error) = self
                .refresh_failures
                .recent_error(&self.upstream.name, subject)
        {
            tracing::warn!(
                upstream = %self.upstream.name,
                provider = %self.oauth_provider_label(),
                subject_id = %crate::util::fingerprint(subject),
                scope = %self.oauth_scope_label(),
                kind = "oauth_needs_reauth",
                elapsed_ms = started.elapsed().as_millis(),
                fallback = "reauthorization_required",
                "upstream oauth: token refresh skipped, recently failed{}",
                transport.suffix()
            );
            return Err(recent_error);
        }

        let access_result = if refresh_due {
            let (coordination, coordination_upstream, coordination_subject) =
                self.refresh_coordination_key(subject).await?;
            let (_, result) = coordination
                .run_shared(&coordination_upstream, &coordination_subject, || async {
                    match manager.get_access_token().await {
                        Ok(_) => Ok(()),
                        Err(error) => Err(self
                            .map_refresh_error_and_maybe_invalidate(
                                error,
                                google_store
                                    .as_ref()
                                    .and_then(GoogleProviderCredentialStore::take_refresh_attempt),
                            )
                            .await),
                    }
                })
                .await;
            result
        } else {
            manager
                .get_access_token()
                .await
                .map(|_| ())
                .map_err(map_auth_error)
        };
        if let Err(mapped) = access_result {
            if refresh_due {
                self.refresh_failures
                    .record_failure(&self.upstream.name, subject, &mapped);
                tracing::warn!(
                    upstream = %self.upstream.name,
                    provider = %self.oauth_provider_label(),
                    subject_id = %crate::util::fingerprint(subject),
                    scope = %self.oauth_scope_label(),
                    kind = mapped.kind(),
                    elapsed_ms = started.elapsed().as_millis(),
                    fallback = "reauthorization_required",
                    "upstream oauth: token refresh failed{}",
                    transport.suffix()
                );
            }
            return Err(mapped);
        }

        if refresh_due {
            let reloaded = manager.initialize_from_store().await.map_err(|error| {
                OauthError::Internal(format!("reload refreshed credential from store: {error}"))
            })?;
            if expected_issuer.is_some() && !reloaded {
                return Err(OauthError::NeedsReauth(
                    "verified team identity credential no longer belongs to the trusted issuer"
                        .into(),
                ));
            }
            self.reconfigure_client_after_store_init(&mut manager, subject)
                .await?;
        }

        // A token that is not due says nothing about the last failed refresh.
        if refresh_due {
            self.refresh_failures.clear(&self.upstream.name, subject);
            tracing::info!(
                upstream = %self.upstream.name,
                provider = %self.oauth_provider_label(),
                subject_id = %crate::util::fingerprint(subject),
                scope = %self.oauth_scope_label(),
                elapsed_ms = started.elapsed().as_millis(),
                fallback = "none",
                "upstream oauth: token refresh succeeded{}",
                transport.suffix()
            );
        }

        Ok(manager)
    }

    /// Resolve the current bearer token for one authenticated subject.
    ///
    /// This reuses the canonical stored-credential initialization and proactive
    /// refresh path. Callers must treat the returned string as a secret and must
    /// never log, persist, or expose it across a sandbox boundary.
    pub async fn access_token_for_subject(&self, subject: &str) -> Result<String, OauthError> {
        let manager = self
            .prepare_stored_authorization_manager(subject, AuthClientTransport::Default, None)
            .await?;
        manager.get_access_token().await.map_err(map_auth_error)
    }

    /// Resolve one user credential only at the team identity provider's exact
    /// operator-configured issuer, including proactive refresh and store reload.
    #[cfg(feature = "http-axum")]
    pub(crate) async fn team_access_token_at_issuer(
        &self,
        subject: &str,
        issuer: &url::Url,
    ) -> Result<String, OauthError> {
        let manager = self
            .prepare_stored_authorization_manager(
                subject,
                AuthClientTransport::Default,
                Some(issuer),
            )
            .await?;
        manager.get_access_token().await.map_err(map_auth_error)
    }

    /// Force a refresh for stored credentials.
    ///
    /// `AuthorizationManager::get_access_token()` only refreshes inside rmcp's
    /// short refresh buffer. Status checks need an explicit refresh so UI state
    /// cannot report a stale credential row as connected.
    pub async fn refresh_auth_client_if_due(&self, subject: &str) -> Result<bool, OauthError> {
        self.refresh_auth_client(subject, None, None).await
    }

    /// Refresh stored credentials whose access token the upstream answered with
    /// 401, although it has not expired. Does nothing when another caller has
    /// replaced `rejected` meanwhile. An unattended grant ignores `rejected` and
    /// renews only when it is due.
    #[cfg(feature = "http-axum")]
    pub(crate) async fn refresh_rejected_auth_client(
        &self,
        subject: &str,
        rejected: &str,
    ) -> Result<bool, OauthError> {
        self.refresh_auth_client(subject, Some(rejected.to_string()), None)
            .await
    }

    /// Renew a rejected verified-team access token using the same bounded
    /// refresh coordinator, retaining the exact trusted issuer on the manager.
    #[cfg(feature = "http-axum")]
    pub(crate) async fn refresh_rejected_team_auth_client(
        &self,
        subject: &str,
        rejected: &str,
        issuer: &url::Url,
    ) -> Result<bool, OauthError> {
        self.refresh_auth_client(subject, Some(rejected.to_string()), Some(issuer.clone()))
            .await
    }

    async fn refresh_auth_client(
        &self,
        subject: &str,
        rejected: Option<String>,
        expected_issuer: Option<url::Url>,
    ) -> Result<bool, OauthError> {
        if expected_issuer.is_some() {
            self.require_team_credential_config()?;
        }
        // Unattended grants retain only their elected provider worker. Let a
        // cancelled status request drop its waiter instead of detaching it.
        if self.is_unattended() {
            return self
                .unattended_credentials(subject, 300)
                .await
                .map(|(_, renewed)| renewed);
        }
        // Once admitted, persist a provider's rotated token even if the status
        // request disappears. Dropping the JoinHandle detaches this bounded
        // provider operation instead of cancelling between exchange and save.
        let manager = self.clone();
        let subject = subject.to_string();
        tokio::spawn(async move {
            manager
                .refresh_auth_client_owned(&subject, rejected.as_deref(), expected_issuer.as_ref())
                .await
        })
        .await
        .map_err(|error| {
            OauthError::Internal(format!("OAuth status refresh task failed: {error}"))
        })?
    }

    async fn refresh_auth_client_owned(
        &self,
        subject: &str,
        rejected: Option<&str>,
        expected_issuer: Option<&url::Url>,
    ) -> Result<bool, OauthError> {
        let started = std::time::Instant::now();
        self.preflight_shared_google_credential().await?;

        // Fast-path callers whose credential is already outside the refresh
        // window. The authoritative due check is repeated by the shared-flight
        // owner below after concurrent callers have joined.
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs() as i64;
        let still_due = self
            .credential_row(subject)
            .await?
            .is_some_and(|row| row.access_token_expires_at - now <= 300);
        if !still_due && rejected.is_none() {
            tracing::debug!(
                upstream = %self.upstream.name,
                provider = %self.oauth_provider_label(),
                subject_id = %crate::util::fingerprint(subject),
                scope = %self.oauth_scope_label(),
                elapsed_ms = started.elapsed().as_millis(),
                coalesced = true,
                "upstream oauth: status refresh satisfied by concurrent caller"
            );
            return Ok(false);
        }
        if let Some(recent_error) = self
            .refresh_failures
            .recent_error(&self.upstream.name, subject)
        {
            tracing::debug!(
                upstream = %self.upstream.name,
                provider = %self.oauth_provider_label(),
                subject_id = %crate::util::fingerprint(subject),
                scope = %self.oauth_scope_label(),
                elapsed_ms = started.elapsed().as_millis(),
                cooldown = true,
                "upstream oauth: status refresh skipped during failure cooldown"
            );
            return Err(recent_error);
        }

        let (mut manager, google_store) = self
            .configured_authorization_manager(
                subject,
                DynamicClientRegistrationUse::StoredCredentials,
                expected_issuer,
                None,
            )
            .await
            .inspect_err(|e| {
                tracing::warn!(
                    upstream = %self.upstream.name,
                    provider = %self.oauth_provider_label(),
                    subject_id = %crate::util::fingerprint(subject),
                    scope = %self.oauth_scope_label(),
                    kind = e.kind(),
                    elapsed_ms = started.elapsed().as_millis(),
                    fallback = "reauthorization_required",
                    "upstream oauth: failed to build refresh manager"
                );
            })?;
        let initialized = manager.initialize_from_store().await.map_err(|e| {
            tracing::warn!(
                upstream = %self.upstream.name,
                provider = %self.oauth_provider_label(),
                subject_id = %crate::util::fingerprint(subject),
                scope = %self.oauth_scope_label(),
                kind = "internal_error",
                elapsed_ms = started.elapsed().as_millis(),
                fallback = "reauthorization_required",
                "upstream oauth: failed to initialize refresh manager from credential store"
            );
            OauthError::Internal(format!("initialize from store: {e}"))
        })?;

        if !initialized {
            return Err(OauthError::NeedsReauth(missing_identity_message(
                &self.upstream.name,
                subject,
                "stored credentials",
            )));
        }

        self.reconfigure_client_after_store_init(&mut manager, subject)
            .await?;

        let (coordination, coordination_upstream, coordination_subject) =
            self.refresh_coordination_key(subject).await?;
        let did_refresh = std::sync::atomic::AtomicBool::new(false);
        let (executed, refresh_result) = coordination
            .run_shared(&coordination_upstream, &coordination_subject, || async {
                let now = now_unix()?;
                let still_due = self
                    .credential_row(subject)
                    .await?
                    .is_some_and(|row| row.access_token_expires_at - now <= 300);
                if !still_due {
                    let Some(rejected) = rejected else {
                        return Ok(());
                    };
                    let current = manager.get_access_token().await.map_err(map_auth_error)?;
                    if current != rejected {
                        return Ok(());
                    }
                }
                did_refresh.store(true, std::sync::atomic::Ordering::Release);
                match manager.refresh_token().await {
                    Ok(_) => Ok(()),
                    Err(error) => Err(self
                        .map_refresh_error_and_maybe_invalidate(
                            error,
                            google_store
                                .as_ref()
                                .and_then(GoogleProviderCredentialStore::take_refresh_attempt),
                        )
                        .await),
                }
            })
            .await;
        if let Err(mapped) = refresh_result {
            self.refresh_failures
                .record_failure(&self.upstream.name, subject, &mapped);
            return Err(mapped);
        }
        self.refresh_failures.clear(&self.upstream.name, subject);
        tracing::info!(
            upstream = %self.upstream.name,
            provider = %self.oauth_provider_label(),
            subject_id = %crate::util::fingerprint(subject),
            scope = %self.oauth_scope_label(),
            elapsed_ms = started.elapsed().as_millis(),
            rejected = rejected.is_some(),
            renewed = did_refresh.load(std::sync::atomic::Ordering::Acquire),
            "upstream oauth: status refresh succeeded"
        );
        Ok(executed && did_refresh.load(std::sync::atomic::Ordering::Acquire))
    }

    pub async fn credential_row(
        &self,
        subject: &str,
    ) -> Result<Option<UpstreamOauthCredentialRow>, OauthError> {
        if self.oauth_config()?.credential.is_google_provider() {
            let row = self
                .google_credential_store(self.effective_scopes()?)?
                .credential_row()
                .await?;
            return row
                .map(|row| {
                    let granted_scopes_json = serde_json::to_string(&row.granted_scopes)
                        .map_err(|error| OauthError::Internal(error.to_string()))?;
                    Ok(UpstreamOauthCredentialRow {
                        upstream_name: self.upstream.name.clone(),
                        subject: subject.to_string(),
                        client_id: row.client_id,
                        granted_scopes_json,
                        token_blob: Vec::new(),
                        token_blob_nonce: Vec::new(),
                        token_received_at: row.token_received_at.unwrap_or(0),
                        access_token_expires_at: row.access_token_expires_at.unwrap_or(0),
                        refresh_token_present: true,
                    })
                })
                .transpose();
        }
        self.sqlite
            .find_upstream_oauth_credentials(&self.upstream.name, subject)
            .await
            .map_err(OauthError::Storage)
    }

    #[cfg(any(test, feature = "test-helpers"))]
    pub async fn subject_for_state(&self, csrf_token: &str) -> Result<Option<String>, OauthError> {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_err(|error| OauthError::Internal(format!("system clock error: {error}")))?
            .as_secs() as i64;
        self.sqlite
            .find_upstream_oauth_state_subject(&self.upstream.name, csrf_token, now)
            .await
            .map_err(OauthError::Storage)
    }

    /// Look up the stored dynamic `client_id` for `subject`, if any.
    ///
    /// Returns `None` when the upstream is not `Dynamic` or when no registration
    /// has been persisted yet. Used by `OauthClientCache` to include the
    /// per-subject `client_id` in the fingerprint so a re-registration is
    /// detected and the stale `AuthClient` is evicted (lab-77y5.13).
    pub async fn stored_dynamic_client_id(
        &self,
        subject: &str,
    ) -> Result<Option<String>, OauthError> {
        self.sqlite
            .find_dynamic_client_registration(&self.upstream.name, subject)
            .await
            .map_err(OauthError::Storage)
    }

    // ---- private helpers ----

    /// Restore the complete configured OAuth client after rmcp loads stored
    /// credentials. `initialize_from_store()` currently calls
    /// `configure_client_id()`, which drops confidential-client secrets. Every
    /// path that may refresh a token must therefore re-apply the resolved client
    /// config before asking rmcp for an access token.
    async fn reconfigure_client_after_store_init(
        &self,
        manager: &mut AuthorizationManager,
        subject: &str,
    ) -> Result<(), OauthError> {
        let scopes_owned = self.effective_scopes()?;
        let scopes: Vec<&str> = scopes_owned.iter().map(String::as_str).collect();
        let client_cfg = self
            .resolve_client_config(
                manager,
                subject,
                &scopes,
                DynamicClientRegistrationUse::StoredCredentials,
            )
            .await?;
        manager.configure_client(client_cfg).map_err(|error| {
            OauthError::Internal(format!(
                "re-configure client with credentials after store init: {error}"
            ))
        })
    }

    async fn configured_authorization_manager(
        &self,
        subject: &str,
        dynamic_registration_use: DynamicClientRegistrationUse,
        expected_issuer: Option<&url::Url>,
        pending_sign_in: Option<&str>,
    ) -> Result<(AuthorizationManager, Option<GoogleProviderCredentialStore>), OauthError> {
        let upstream_url = self.upstream_url()?;
        let scopes_owned = self.effective_scopes()?;
        let scopes: Vec<&str> = scopes_owned.iter().map(String::as_str).collect();

        let client = Arc::new(TrustedOriginOAuthHttpClient::new(upstream_url.as_str())?);
        let mut manager =
            authorization_manager_with_client(upstream_url.as_str(), Arc::clone(&client)).await?;
        if let Some(expected) = expected_issuer {
            if !url::Url::parse(upstream_url.as_str())
                .is_ok_and(|url| url.origin() == expected.origin())
            {
                return Err(OauthError::IssuerMismatch(
                    "verified team MCP upstream and issuer differ".into(),
                ));
            }
            manager
                .set_expected_issuer(expected.as_str())
                .map_err(map_auth_error)?;
        } else {
            self.pin_google_provider_issuer(&mut manager)?;
        }
        self.trust_configured_endpoint_origins(&mut manager)?;

        let google_store =
            self.install_credential_store(&mut manager, subject, scopes_owned.clone())?;
        let state_store = SqliteStateStore::new(self.sqlite.clone(), &self.upstream.name, subject);
        manager.set_state_store(state_store);

        let metadata = self.get_or_discover_metadata(&mut manager, false).await?;
        if let Some(expected) = expected_issuer {
            verify_team_metadata(expected, &metadata)?;
        }
        Self::verify_s256(&metadata.code_challenge_methods_supported)?;
        if let Some(csrf_token) = pending_sign_in
            && self
                .sqlite
                .dpop_step_key(DpopBoundStep::Upstream(csrf_token))
                .await
                .map_err(OauthError::Storage)?
                .is_some()
            && let Some(key) =
                crate::upstream::dpop::key_for(&self.key, &self.upstream.name, subject)
        {
            client.bind_grants_to(key);
        }
        manager.set_metadata(metadata);

        let client_cfg = self
            .resolve_client_config(&mut manager, subject, &scopes, dynamic_registration_use)
            .await?;
        manager
            .configure_client(client_cfg)
            .map_err(map_configure_client_error)?;
        Ok((manager, google_store))
    }

    /// Pin Google's issuer on the rmcp manager for `google_provider` sources.
    ///
    /// rmcp then checks the issuer when it discovers metadata and again in
    /// `configure_client`, which also covers metadata that Labby cached or
    /// found through its own published-metadata fallback.
    fn pin_google_provider_issuer(
        &self,
        manager: &mut AuthorizationManager,
    ) -> Result<(), OauthError> {
        if !self.oauth_config()?.credential.is_google_provider() {
            return Ok(());
        }
        manager
            .set_expected_issuer(GOOGLE_PROVIDER_ISSUER)
            .map_err(map_auth_error)
    }

    /// Accept a callback without `iss` from a server whose sign-in page is on
    /// an origin the administrator listed in `additional_endpoint_origins`.
    ///
    /// rmcp refuses one by default when that page is on another origin than
    /// the issuer. Labby refuses such a server before the sign-in starts
    /// ([`Self::verify_issuer_binding`]) unless its origin is listed, so the
    /// listing is the decision to trust it. A server that says it sends `iss`
    /// must still send it, and a wrong `iss` is always refused.
    fn trust_configured_endpoint_origins(
        &self,
        manager: &mut AuthorizationManager,
    ) -> Result<(), OauthError> {
        let listed = !self.oauth_config()?.additional_endpoint_origins.is_empty();
        manager.set_allow_missing_response_issuer(listed);
        Ok(())
    }

    fn effective_scopes(&self) -> Result<Vec<String>, OauthError> {
        let oauth = self.oauth_config()?;
        let mut scopes = oauth.scopes.clone().unwrap_or_default();
        if oauth.credential.is_google_provider() {
            for scope in ["openid", "email", "profile"] {
                if !scopes.iter().any(|candidate| candidate == scope) {
                    scopes.push(scope.to_string());
                }
            }
        }
        scopes.sort();
        scopes.dedup();
        Ok(scopes)
    }

    fn google_credential_store(
        &self,
        required_scopes: Vec<String>,
    ) -> Result<GoogleProviderCredentialStore, OauthError> {
        let oauth = self.oauth_config()?;
        let UpstreamOauthCredentialSource::GoogleProvider { account } = &oauth.credential else {
            return Err(OauthError::Internal(
                "Google provider credential store requested for dedicated OAuth source".to_string(),
            ));
        };
        let UpstreamOauthRegistration::Preregistered {
            client_id,
            client_secret_env,
        } = &oauth.registration
        else {
            return Err(OauthError::ClientMismatch(
                "google_provider credentials require preregistered OAuth client metadata"
                    .to_string(),
            ));
        };
        let client_secret = client_secret_env
            .as_deref()
            .map(std::env::var)
            .transpose()
            .map_err(|error| {
                OauthError::Internal(format!(
                    "read Google OAuth client secret environment variable: {error}"
                ))
            })?
            .unwrap_or_default();
        let redirect_uri = url::Url::parse(self.redirect_uri.as_str()).map_err(|error| {
            OauthError::Internal(format!("parse upstream OAuth redirect URI: {error}"))
        })?;
        let provider = GoogleProvider::new(client_id.clone(), client_secret, redirect_uri)
            .map_err(|error| OauthError::Internal(error.to_string()))?;
        Ok(GoogleProviderCredentialStore::new(
            self.sqlite.clone(),
            Arc::new(provider),
            account.clone(),
            client_id.clone(),
            required_scopes,
        ))
    }

    fn install_credential_store(
        &self,
        manager: &mut AuthorizationManager,
        subject: &str,
        required_scopes: Vec<String>,
    ) -> Result<Option<GoogleProviderCredentialStore>, OauthError> {
        match &self.oauth_config()?.credential {
            UpstreamOauthCredentialSource::Dedicated => {
                let mut store = SqliteCredentialStore::new(
                    self.sqlite.clone(),
                    self.key.clone(),
                    &self.upstream.name,
                    subject,
                )
                .with_grant_binding(None);
                if let Some(handler) = &self.refresh_rejection_handler {
                    store = store.with_refresh_rejection_handler(Arc::clone(handler));
                }
                manager.set_credential_store(store);
                Ok(None)
            }
            UpstreamOauthCredentialSource::GoogleProvider { .. } => {
                let mut store = self.google_credential_store(required_scopes)?;
                if let Some(handler) = &self.refresh_rejection_handler {
                    store = store.with_refresh_rejection_handler(Arc::clone(handler));
                }
                manager.set_credential_store(store.clone());
                Ok(Some(store))
            }
        }
    }

    async fn acquire_refresh_lock(
        &self,
        subject: &str,
    ) -> Result<Arc<tokio::sync::Mutex<()>>, OauthError> {
        match self.upstream.oauth.as_ref().map(|oauth| &oauth.credential) {
            Some(UpstreamOauthCredentialSource::GoogleProvider { account }) => {
                let store = self.google_credential_store(self.effective_scopes()?)?;
                let account_key = match store.credential_row().await? {
                    Some(row) => row.subject,
                    None => account
                        .clone()
                        .unwrap_or_else(|| "<unbound-google-provider>".to_string()),
                };
                Ok(crate::google_refresh::lock(&account_key))
            }
            _ => Ok(self.locks.acquire(&self.upstream.name, subject)),
        }
    }

    async fn preflight_shared_google_credential(&self) -> Result<(), OauthError> {
        if !self.oauth_config()?.credential.is_google_provider() {
            return Ok(());
        }
        let store = self.google_credential_store(self.effective_scopes()?)?;
        if store.validated_credential_row().await?.is_none() {
            return Err(OauthError::NeedsReauth(
                "no central Google provider credential is available".to_string(),
            ));
        }
        Ok(())
    }

    async fn refresh_coordination_key(
        &self,
        subject: &str,
    ) -> Result<(Arc<RefreshLocks>, String, String), OauthError> {
        if !self.oauth_config()?.credential.is_google_provider() {
            return Ok((
                Arc::clone(&self.locks),
                self.upstream.name.clone(),
                subject.to_string(),
            ));
        }
        let row = self
            .google_credential_store(self.effective_scopes()?)?
            .credential_row()
            .await?
            .ok_or_else(|| {
                OauthError::NeedsReauth(
                    "no central Google provider credential is available".to_string(),
                )
            })?;
        Ok((
            Arc::clone(SHARED_GOOGLE_REFRESH_FLIGHTS.get_or_init(|| Arc::new(RefreshLocks::new()))),
            "<shared-google-provider>".to_string(),
            row.subject,
        ))
    }

    async fn map_refresh_error_and_maybe_invalidate(
        &self,
        error: rmcp::transport::AuthError,
        attempted_google_generation: Option<(String, i64, i64)>,
    ) -> OauthError {
        let (terminal, mapped) = map_refresh_error(error);
        if terminal
            && self
                .oauth_config()
                .is_ok_and(|oauth| oauth.credential.is_google_provider())
        {
            match attempted_google_generation {
                Some((attempted_subject, attempted_generation, attempted_epoch)) => {
                    match self
                        .sqlite
                        .invalidate_google_provider_credential(
                            &attempted_subject,
                            attempted_generation,
                            attempted_epoch,
                        )
                        .await
                    {
                        Ok(invalidation) => tracing::warn!(
                            upstream = %self.upstream.name,
                            subject_id = %crate::util::fingerprint(&attempted_subject),
                            provider_generation = attempted_generation,
                            invalidated = invalidation.invalidated,
                            revoked_refresh_tokens = invalidation.revoked_refresh_tokens,
                            revoked_authorization_codes = invalidation.revoked_authorization_codes,
                            kind = mapped.kind(),
                            "terminal shared Google refresh failure invalidated provider credential"
                        ),
                        Err(invalidate_error) => tracing::warn!(
                            upstream = %self.upstream.name,
                            subject_id = %crate::util::fingerprint(&attempted_subject),
                            provider_generation = attempted_generation,
                            kind = "internal_error",
                            error = %invalidate_error,
                            "failed to invalidate terminal shared Google credential"
                        ),
                    }
                }
                None => tracing::warn!(
                    upstream = %self.upstream.name,
                    kind = mapped.kind(),
                    "shared Google credential invalidation skipped because failed attempt generation was unavailable"
                ),
            }
        }
        mapped
    }

    /// The key to bind a new grant to (DPoP), if the setting is on and both the
    /// server and its authorization server take the kind of proof Labby makes.
    /// Everywhere else the grant is a bearer one, as without the setting.
    async fn new_grant_key(
        &self,
        metadata: &AuthorizationMetadata,
        subject: &str,
    ) -> Option<Arc<ProofKey>> {
        if !crate::dpop::enabled()
            || self.oauth_config().ok()?.credential.is_google_provider()
            || !takes_labby_proofs(
                metadata
                    .additional_fields
                    .get("dpop_signing_alg_values_supported"),
            )
        {
            return None;
        }
        let takes_dpop = match discovery::resource_takes_dpop(self.upstream_url().ok()?.as_str())
            .await
        {
            Some(answer) => answer,
            None => {
                // A failed lookup must not turn a bound sign-in into a bearer one.
                let bound = self.stored_grant_is_bound(subject).await;
                tracing::warn!(
                    upstream = %self.upstream.name,
                    subject_id = %crate::util::fingerprint(subject),
                    bound,
                    "upstream oauth: could not find out if the server takes DPoP, keeping the last sign-in's kind"
                );
                bound
            }
        };
        if !takes_dpop {
            return None;
        }
        info!(
            upstream = %self.upstream.name,
            subject_id = %crate::util::fingerprint(subject),
            "upstream oauth: server takes DPoP, asking for a token tied to Labby's key"
        );
        crate::upstream::dpop::key_for(&self.key, &self.upstream.name, subject)
    }

    async fn stored_grant_is_bound(&self, subject: &str) -> bool {
        let store = SqliteCredentialStore::new(
            self.sqlite.clone(),
            self.key.clone(),
            &self.upstream.name,
            subject,
        );
        match rmcp::transport::auth::CredentialStore::load(&store).await {
            Ok(stored) => stored
                .and_then(|stored| stored.token_response)
                .is_some_and(|token| {
                    oauth2::TokenResponse::token_type(&token)
                        .as_ref()
                        .eq_ignore_ascii_case("dpop")
                }),
            // Only an unreadable credential gets here. A server that takes no
            // DPoP answers the bound request with a bearer token or an error;
            // the other guess would quietly lose the binding.
            Err(_) => true,
        }
    }

    fn oauth_config(
        &self,
    ) -> Result<&labby_runtime::gateway_config::UpstreamOauthConfig, OauthError> {
        self.upstream
            .oauth
            .as_ref()
            .ok_or_else(|| OauthError::Internal("upstream has no oauth config".to_string()))
    }

    fn oauth_scope_label(&self) -> String {
        let scopes = self
            .upstream
            .oauth
            .as_ref()
            .and_then(|cfg| cfg.scopes.as_ref())
            .map(Vec::as_slice)
            .unwrap_or_default();
        bounded_scope_label(scopes)
    }

    fn oauth_provider_label(&self) -> String {
        self.upstream.name.clone()
    }

    fn log_expiring_token(&self, subject: &str, state: &TokenRefreshState, elapsed_ms: u128) {
        if state.seconds_until_expiry <= TOKEN_EXPIRY_WARNING_SECS {
            tracing::warn!(
                upstream = %self.upstream.name,
                provider = %self.oauth_provider_label(),
                subject_id = %crate::util::fingerprint(subject),
                scope = %self.oauth_scope_label(),
                seconds_until_expiry = state.seconds_until_expiry,
                refresh_token_present = state.refresh_token_present,
                elapsed_ms,
                "upstream oauth: access token nearing expiry"
            );
        }
    }

    fn log_refresh_attempt(&self, subject: &str, state: &TokenRefreshState, elapsed_ms: u128) {
        if !state.refresh_due() {
            return;
        }

        if state.refresh_token_present {
            tracing::info!(
                upstream = %self.upstream.name,
                provider = %self.oauth_provider_label(),
                subject_id = %crate::util::fingerprint(subject),
                scope = %self.oauth_scope_label(),
                seconds_until_expiry = state.seconds_until_expiry,
                elapsed_ms,
                "upstream oauth: token refresh attempt"
            );
        } else {
            tracing::warn!(
                upstream = %self.upstream.name,
                provider = %self.oauth_provider_label(),
                subject_id = %crate::util::fingerprint(subject),
                scope = %self.oauth_scope_label(),
                seconds_until_expiry = state.seconds_until_expiry,
                kind = "oauth_needs_reauth",
                elapsed_ms,
                fallback = "reauthorization_required",
                "upstream oauth: access token expired or near expiry without refresh token"
            );
        }
    }

    fn upstream_url(&self) -> Result<Arc<String>, OauthError> {
        let canonical = self
            .upstream
            .canonical_url()
            .ok_or_else(|| OauthError::Internal("upstream has no url".to_string()))?
            .map_err(|e| OauthError::Internal(format!("invalid upstream url: {e}")))?;
        Ok(Arc::new(canonical))
    }

    /// Fetch AS metadata, caching the result for subsequent calls.
    ///
    /// Enforces issuer binding per RFC 8414: `issuer` MUST be present and the
    /// `authorization_endpoint` + `token_endpoint` MUST share its origin. Rejects
    /// silent issuer drift between the first and subsequent discovery calls.
    ///
    /// Uses a single write-lock acquisition to avoid a TOCTOU race between a
    /// read-lock check and a subsequent write-lock cache update.
    async fn get_or_discover_metadata(
        &self,
        manager: &mut AuthorizationManager,
        initial_scope_selection: bool,
    ) -> Result<AuthorizationMetadata, OauthError> {
        let mut cache = self.metadata_cache.write().await;
        // Resource challenge and metadata scope hints belong to this rmcp
        // manager. AS metadata alone cannot restore them on a cached login.
        if !initial_scope_selection && let Some(meta) = cache.clone() {
            return Ok(meta);
        }

        let resolution = manager.resolve_metadata().await;
        let mut metadata = match resolution {
            Ok(resolution) if resolution.source.is_discovered() => resolution.metadata,
            resolution => match discover_published_metadata(self.upstream_url()?.as_str()).await? {
                Some(metadata) => metadata,
                None => {
                    let detail = resolution
                        .err()
                        .map(|error| error.to_string())
                        .unwrap_or_else(|| "no published OAuth metadata".to_string());
                    return Err(OauthError::Internal(format!("discover metadata: {detail}")));
                }
            },
        };

        if self.upstream.name == "swag" {
            metadata.authorization_endpoint = metadata
                .authorization_endpoint
                .replace("/mcp/authorize", "/authorize");
            metadata.token_endpoint = metadata.token_endpoint.replace("/mcp/token", "/token");
            if let Some(reg) = metadata.registration_endpoint.as_ref() {
                metadata.registration_endpoint = Some(reg.replace("/mcp/register", "/register"));
            }
        }

        self.verify_issuer_binding(&metadata)?;
        if cache.as_ref().is_some_and(|cached| {
            cached
                .issuer
                .as_deref()
                .map(|issuer| issuer.trim_end_matches('/'))
                != metadata
                    .issuer
                    .as_deref()
                    .map(|issuer| issuer.trim_end_matches('/'))
        }) {
            return Err(OauthError::IssuerMismatch(
                "authorization issuer changed during initial scope discovery".to_string(),
            ));
        }

        *cache = Some(metadata.clone());
        Ok(metadata)
    }

    /// RFC 8414 §3 issuer binding: `issuer` must be present, and every
    /// non-jwks endpoint origin (scheme + host + port) must match the
    /// issuer origin. This is stricter than a host-only check: it rejects
    /// endpoints served over a different scheme (e.g. http vs https) or
    /// on a different port, which a host-only comparison would miss.
    fn verify_issuer_binding(&self, metadata: &AuthorizationMetadata) -> Result<(), OauthError> {
        let issuer_raw = metadata.issuer.as_deref().ok_or_else(|| {
            OauthError::IssuerMismatch(format!(
                "AS metadata for upstream '{}' is missing required `issuer` claim",
                self.upstream.name
            ))
        })?;
        // Normalize the issuer: strip trailing slashes for a canonical form.
        let issuer_normalized = issuer_raw.trim_end_matches('/');
        let issuer_origin = url_origin(issuer_normalized).ok_or_else(|| {
            OauthError::IssuerMismatch(format!("issuer `{issuer_raw}` is not a valid URL"))
        })?;
        for (label, endpoint) in [
            (
                "authorization_endpoint",
                Some(metadata.authorization_endpoint.as_str()),
            ),
            ("token_endpoint", Some(metadata.token_endpoint.as_str())),
            (
                "registration_endpoint",
                metadata.registration_endpoint.as_deref(),
            ),
        ] {
            let Some(endpoint) = endpoint else { continue };
            let Some(origin) = url_origin(endpoint) else {
                return Err(OauthError::IssuerMismatch(format!(
                    "{label} `{endpoint}` is not a valid URL"
                )));
            };
            let configured_split_origin = self.upstream.oauth.as_ref().is_some_and(|oauth| {
                configured_endpoint_origin_matches(&oauth.additional_endpoint_origins, &origin)
            });
            if origin != issuer_origin && !configured_split_origin {
                return Err(OauthError::IssuerMismatch(format!(
                    "{label} origin `{origin}` does not match issuer origin `{issuer_origin}`"
                )));
            }
        }
        Ok(())
    }

    fn verify_s256(methods: &Option<Vec<String>>) -> Result<(), OauthError> {
        match methods {
            Some(methods) if methods.iter().any(|m| m == "S256") => Ok(()),
            Some(methods) => Err(OauthError::UnsupportedMethod(format!(
                "AS does not advertise S256 PKCE; advertised methods: {methods:?}"
            ))),
            None => Err(OauthError::UnsupportedMethod(
                "AS did not advertise code_challenge_methods_supported; S256 is required"
                    .to_string(),
            )),
        }
    }

    async fn resolve_client_config(
        &self,
        manager: &mut AuthorizationManager,
        subject: &str,
        scopes: &[&str],
        dynamic_registration_use: DynamicClientRegistrationUse,
    ) -> Result<OAuthClientConfig, OauthError> {
        let oauth_cfg = self.oauth_config()?;
        match &oauth_cfg.registration {
            UpstreamOauthRegistration::Preregistered {
                client_id,
                client_secret_env,
            } => {
                let secret = match client_secret_env.as_deref() {
                    None => None,
                    Some(var) => {
                        let val = std::env::var(var).unwrap_or_default();
                        if val.is_empty() {
                            return Err(OauthError::Internal(format!(
                                "client_secret_env '{var}' is configured but env var '{var}' is not set or is empty"
                            )));
                        }
                        Some(val)
                    }
                };

                let mut cfg = OAuthClientConfig::new(client_id.clone(), self.redirect_uri.as_str());
                if let Some(s) = secret {
                    cfg = cfg.with_client_secret(s);
                }
                cfg = cfg.with_scopes(scopes.iter().map(|s| s.to_string()).collect());
                Ok(cfg)
            }
            UpstreamOauthRegistration::Dynamic => {
                // Dynamic registration (RFC 7591) has two different lifetimes:
                //   1. Stored credentials are durable and remain authoritative after
                //      a successful token exchange for normal MCP calls.
                //   2. The dynamic registration row is only pending state between
                //      begin_authorization and callback. It survives Lab restarts, but
                //      must not be reused to start a new flow because upstream AS state
                //      can be reset independently, leaving a stale client_id behind.

                match dynamic_registration_use {
                    DynamicClientRegistrationUse::StoredCredentials => {
                        if let Some(row) = self
                            .sqlite
                            .find_upstream_oauth_credentials(&self.upstream.name, subject)
                            .await
                            .map_err(OauthError::Storage)?
                        {
                            let mut cfg =
                                OAuthClientConfig::new(row.client_id, self.redirect_uri.as_str());
                            cfg = cfg.with_scopes(scopes.iter().map(|s| s.to_string()).collect());
                            return Ok(cfg);
                        }

                        return Err(OauthError::NeedsReauth(missing_identity_message(
                            &self.upstream.name,
                            subject,
                            "stored credentials",
                        )));
                    }
                    DynamicClientRegistrationUse::CompleteAuthorization => {
                        // Callback/token exchange path: use the client_id created
                        // by the begin_authorization call. This keeps callbacks
                        // valid across Lab process restarts and lets an explicit
                        // reauth flow replace stale stored credentials.
                        if let Some(client_id) = self
                            .sqlite
                            .find_dynamic_client_registration(&self.upstream.name, subject)
                            .await
                            .map_err(OauthError::Storage)?
                        {
                            let mut cfg =
                                OAuthClientConfig::new(client_id, self.redirect_uri.as_str());
                            cfg = cfg.with_scopes(scopes.iter().map(|s| s.to_string()).collect());
                            return Ok(cfg);
                        }

                        return Err(OauthError::NeedsReauth(missing_identity_message(
                            &self.upstream.name,
                            subject,
                            "dynamic client registration",
                        )));
                    }
                    DynamicClientRegistrationUse::BeginAuthorization => {}
                }

                // Beginning a new flow: register with the AS every time there are
                // no stored credentials. This self-heals when the upstream AS loses
                // its dynamic-client DB while Lab still has an old pending row.
                let cfg = manager
                    .register_client("lab", self.redirect_uri.as_str(), scopes)
                    .await
                    .map_err(|e| OauthError::Internal(format!("dynamic registration: {e}")))?;

                self.sqlite
                    .save_dynamic_client_registration(&self.upstream.name, subject, &cfg.client_id)
                    .await
                    .map_err(OauthError::Storage)?;

                // Read back the persisted value to use the DB-canonical client_id.
                let canonical_client_id = self
                    .sqlite
                    .find_dynamic_client_registration(&self.upstream.name, subject)
                    .await
                    .map_err(OauthError::Storage)?
                    .ok_or_else(|| {
                        OauthError::Internal(
                            "dynamic registration saved but read-back returned nothing".to_string(),
                        )
                    })?;

                let mut canonical_cfg =
                    OAuthClientConfig::new(canonical_client_id, self.redirect_uri.as_str());
                canonical_cfg =
                    canonical_cfg.with_scopes(scopes.iter().map(|s| s.to_string()).collect());
                Ok(canonical_cfg)
            }
            UpstreamOauthRegistration::ClientMetadataDocument { url } => {
                // Client ID Metadata Document (CIMD): the metadata-document URL
                // *is* the client identifier. No registration_endpoint call is
                // issued — the AS fetches the document itself when it first sees
                // the client_id. We construct the OAuth client locally.
                let parsed = url::Url::parse(url).map_err(|e| {
                    OauthError::Internal(format!("invalid client_metadata_document url: {e}"))
                })?;
                if parsed.scheme() != "https" {
                    return Err(OauthError::Internal(format!(
                        "client_metadata_document url must use https, got `{}`",
                        parsed.scheme()
                    )));
                }
                let cfg = OAuthClientConfig::new(url.clone(), self.redirect_uri.as_str())
                    .with_scopes(scopes.iter().map(|s| s.to_string()).collect());
                Ok(cfg)
            }
        }
    }
}

struct TokenRefreshState {
    seconds_until_expiry: i64,
    refresh_token_present: bool,
}

impl TokenRefreshState {
    fn from_row(row: &UpstreamOauthCredentialRow, now: i64) -> Option<Self> {
        if row.access_token_expires_at <= 0 {
            return None;
        }
        Some(Self {
            seconds_until_expiry: row.access_token_expires_at.saturating_sub(now),
            refresh_token_present: row.refresh_token_present,
        })
    }

    fn refresh_due(&self) -> bool {
        self.seconds_until_expiry <= PROACTIVE_REFRESH_WINDOW_SECS
    }
}

fn now_unix() -> Result<i64, OauthError> {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_err(|error| OauthError::Internal(format!("system clock error: {error}")))
        .map(|duration| duration.as_secs() as i64)
}

fn missing_identity_message(upstream: &str, subject: &str, identity: &str) -> String {
    format!(
        "no {identity} for upstream '{upstream}' actor '{}'. Authorization is specific to the caller; authorization for a different identity does not authorize this caller. A successful browser flow may belong to a shared identity instead. Check the connector account and granted scopes before repeating authorization.",
        crate::util::fingerprint(subject)
    )
}

fn map_refresh_error(error: rmcp::transport::AuthError) -> (bool, OauthError) {
    if matches!(error, rmcp::transport::AuthError::CredentialStoreError(_)) {
        return (false, map_auth_error(error));
    }
    let terminal = match &error {
        rmcp::transport::AuthError::AuthorizationRequired
        | rmcp::transport::AuthError::TokenRefreshRejected(_) => true,
        rmcp::transport::AuthError::TokenRefreshFailed(message) => {
            let message = message.to_ascii_lowercase();
            message.contains("invalid_grant")
                || message.contains("invalid refresh token")
                || message.contains("refresh token has been revoked")
                || message.contains("refresh token expired")
        }
        _ => false,
    };
    if terminal {
        (true, map_auth_error(error))
    } else {
        (
            false,
            OauthError::Egress {
                kind: OAuthEgressKind::UpstreamError,
                message: error.to_string(),
            },
        )
    }
}

fn map_auth_error(e: rmcp::transport::AuthError) -> OauthError {
    match e {
        rmcp::transport::AuthError::AuthorizationRequired => {
            OauthError::NeedsReauth("authorization required".to_string())
        }
        rmcp::transport::AuthError::TokenExchangeFailed(msg) => OauthError::Internal(msg),
        rmcp::transport::AuthError::TokenRefreshFailed(msg) => {
            OauthError::NeedsReauth(format!("token refresh failed: {msg}"))
        }
        rmcp::transport::AuthError::TokenRefreshRejected(msg) => {
            OauthError::NeedsReauth(format!("refresh token rejected: {msg}"))
        }
        rmcp::transport::AuthError::CredentialStoreError(_) => OauthError::Internal(
            "OAuth credential store coordination failed; retry the request".to_string(),
        ),
        rmcp::transport::AuthError::AuthorizationServerMismatch {
            expected_issuer,
            received_issuer,
        } => OauthError::IssuerMismatch(format!(
            "expected authorization server issuer `{expected_issuer}`, received `{received_issuer}`"
        )),
        rmcp::transport::AuthError::AuthorizationServerMissingIssuer { expected_issuer } => {
            OauthError::IssuerMismatch(format!(
                "authorization response is missing required issuer `{expected_issuer}`"
            ))
        }
        other => OauthError::Internal(other.to_string()),
    }
}

/// Keep rmcp's issuer checks in `configure_client` as issuer mismatches.
fn map_configure_client_error(error: rmcp::transport::AuthError) -> OauthError {
    match error {
        rmcp::transport::AuthError::AuthorizationServerMismatch { .. }
        | rmcp::transport::AuthError::AuthorizationServerMissingIssuer { .. } => {
            map_auth_error(error)
        }
        other => OauthError::Internal(format!("configure client: {other}")),
    }
}

#[cfg(test)]
mod url_tests {
    use super::{
        AuthorizationMetadata, MAX_AUTHORIZATION_SERVERS, ProtectedResourceMetadata,
        UpstreamOauthManager, authorization_metadata_candidates, bounded_authorization_servers,
        discover_published_metadata, google_offline_access_url, map_auth_error, map_refresh_error,
        missing_identity_message,
    };
    use crate::upstream::store::SqliteCredentialStore;
    use crate::upstream::types::OauthError;
    use labby_runtime::gateway_config::{
        UpstreamConfig, UpstreamOauthConfig, UpstreamOauthCredentialSource, UpstreamOauthMode,
        UpstreamOauthRegistration,
    };
    use oauth2::{AccessToken, RefreshToken, basic::BasicTokenType};
    use rmcp_client::transport::auth::{
        CredentialStore, OAuthTokenResponse, StoredCredentials, VendorExtraTokenFields,
    };
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    #[test]
    fn rejected_refresh_token_maps_to_reauthorization() {
        let error = map_auth_error(rmcp_client::transport::AuthError::TokenRefreshRejected(
            "invalid_grant".to_string(),
        ));
        assert!(matches!(error, OauthError::NeedsReauth(_)));
    }

    #[test]
    fn credential_store_error_mapping_does_not_disclose_backend_detail() {
        let error = map_auth_error(rmcp_client::transport::AuthError::CredentialStoreError(
            "database=/private/auth.db token=secret".to_string(),
        ));
        assert_eq!(
            error.to_string(),
            "internal_error: OAuth credential store coordination failed; retry the request"
        );
    }

    #[test]
    fn refresh_credential_store_error_is_nonterminal_and_sanitized() {
        let sentinel = "database=/private/auth.db token=secret";
        let (terminal, error) = map_refresh_error(
            rmcp_client::transport::AuthError::CredentialStoreError(sentinel.to_string()),
        );
        assert!(!terminal);
        assert_eq!(
            error.to_string(),
            "internal_error: OAuth credential store coordination failed; retry the request"
        );
        assert!(!error.to_string().contains(sentinel));
    }

    #[test]
    fn user_visible_identity_errors_never_include_raw_subjects() {
        let sentinel = "raw-subject-sentinel@example.com";
        let message = missing_identity_message("calendar", sentinel, "stored credentials");
        assert!(!message.contains(sentinel));
        assert!(message.contains(&crate::util::fingerprint(sentinel)));
    }

    #[test]
    fn missing_credentials_explain_caller_scope_without_granting_access() {
        let message = missing_identity_message("linear", "personal-user", "stored credentials");
        assert!(message.contains("Authorization is specific to the caller"));
        assert!(message.contains("does not authorize this caller"));
        assert!(!message.contains("personal-user"));
    }

    #[test]
    fn oauth_scope_log_label_is_bounded_and_redacted() {
        let sentinel = "sentinel-upstream-oauth-scope-secret";
        let label = super::bounded_scope_label(&[sentinel.to_string(), "second-scope".to_string()]);

        assert!(!label.contains(sentinel), "{label}");
        assert!(label.starts_with("count=2;id="), "{label}");
        assert_eq!(label.len(), "count=2;id=".len() + 12);
    }

    #[test]
    fn transient_refresh_failure_preserves_typed_egress_kind() {
        let (terminal, error) =
            map_refresh_error(rmcp_client::transport::AuthError::TokenRefreshFailed(
                "provider temporarily unavailable".to_string(),
            ));
        assert!(!terminal);
        assert!(matches!(error, OauthError::Egress { .. }));
        assert_eq!(error.kind(), "upstream_error");
    }

    #[test]
    fn callback_issuer_errors_preserve_issuer_mismatch_kind() {
        for error in [
            rmcp_client::transport::AuthError::AuthorizationServerMismatch {
                expected_issuer: "https://auth.example".to_string(),
                received_issuer: "https://evil.example".to_string(),
            },
            rmcp_client::transport::AuthError::AuthorizationServerMissingIssuer {
                expected_issuer: "https://auth.example".to_string(),
            },
        ] {
            assert!(matches!(
                map_auth_error(error),
                OauthError::IssuerMismatch(_)
            ));
        }
    }

    #[test]
    fn authorization_server_list_is_deduplicated_and_bounded() {
        let duplicate = ProtectedResourceMetadata {
            dpop_signing_alg_values_supported: None,
            resource: None,
            authorization_server: Some("https://auth.example".to_string()),
            authorization_servers: Some(vec!["https://auth.example".to_string()]),
        };
        assert_eq!(bounded_authorization_servers(duplicate).unwrap().len(), 1);

        let excessive = ProtectedResourceMetadata {
            dpop_signing_alg_values_supported: None,
            resource: None,
            authorization_server: None,
            authorization_servers: Some(
                (0..=MAX_AUTHORIZATION_SERVERS)
                    .map(|index| format!("https://auth-{index}.example"))
                    .collect(),
            ),
        };
        let error = bounded_authorization_servers(excessive).unwrap_err();
        assert_eq!(error.kind(), "validation_failed");
    }

    #[test]
    fn authorization_metadata_candidates_preserve_issuer_path_and_priority() {
        let issuer = url::Url::parse("https://auth.example/tenant").unwrap();
        let candidates = authorization_metadata_candidates(&issuer);
        assert_eq!(
            candidates.iter().map(url::Url::as_str).collect::<Vec<_>>(),
            vec![
                "https://auth.example/.well-known/oauth-authorization-server/tenant",
                "https://auth.example/.well-known/openid-configuration/tenant",
                "https://auth.example/tenant/.well-known/openid-configuration",
            ]
        );
    }

    #[tokio::test]
    async fn published_metadata_rejects_issuer_not_identical_to_selected_server() {
        let server = MockServer::start().await;
        let upstream = format!("{}/mcp", server.uri());
        Mock::given(method("GET"))
            .and(path("/.well-known/oauth-protected-resource/mcp"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "resource": upstream,
                "authorization_servers": [format!("{}/issuer", server.uri())]
            })))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/.well-known/oauth-authorization-server/issuer"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "issuer": format!("{}/issuer/", server.uri()),
                "authorization_endpoint": format!("{}/authorize", server.uri()),
                "token_endpoint": format!("{}/token", server.uri()),
                "code_challenge_methods_supported": ["S256"]
            })))
            .mount(&server)
            .await;

        let error = discover_published_metadata(&upstream).await.unwrap_err();
        assert!(matches!(error, OauthError::IssuerMismatch(_)));
    }

    #[tokio::test]
    async fn published_metadata_rejects_google_shaped_document_for_non_google_selected_issuer() {
        let server = MockServer::start().await;
        let upstream = format!("{}/mcp", server.uri());
        Mock::given(method("GET"))
            .and(path("/.well-known/oauth-protected-resource/mcp"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "resource": upstream,
                "authorization_servers": [format!("{}/selected", server.uri())]
            })))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/.well-known/oauth-authorization-server/selected"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "issuer": "https://accounts.google.com",
                "authorization_endpoint": "https://accounts.google.com/o/oauth2/v2/auth",
                "token_endpoint": "https://oauth2.googleapis.com/token",
                "code_challenge_methods_supported": ["S256"]
            })))
            .mount(&server)
            .await;

        let error = discover_published_metadata(&upstream).await.unwrap_err();
        assert!(matches!(error, OauthError::IssuerMismatch(_)));
    }

    #[tokio::test]
    async fn published_metadata_rejects_invalid_upstream_as_validation_error() {
        let error = discover_published_metadata("not a URL")
            .await
            .expect_err("invalid URL must fail before discovery");
        assert_eq!(error.kind(), "validation_failed");
        assert_eq!(error.http_status_code(), 400);
    }

    #[tokio::test]
    async fn malformed_authorization_server_does_not_block_later_valid_entry() {
        let server = MockServer::start().await;
        let upstream = format!("{}/mcp", server.uri());
        Mock::given(method("GET"))
            .and(path("/.well-known/oauth-protected-resource/mcp"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "resource": upstream,
                "authorization_servers": ["http://[", server.uri()]
            })))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/.well-known/oauth-authorization-server"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "issuer": server.uri(),
                "authorization_endpoint": format!("{}/authorize", server.uri()),
                "token_endpoint": format!("{}/token", server.uri()),
                "code_challenge_methods_supported": ["S256"]
            })))
            .mount(&server)
            .await;

        let metadata = discover_published_metadata(&upstream)
            .await
            .expect("later valid authorization server must remain usable")
            .expect("metadata");
        assert_eq!(metadata.issuer.as_deref(), Some(server.uri().as_str()));
    }

    #[tokio::test]
    async fn default_and_supplied_transports_share_missing_credential_policy() {
        let dir = tempfile::tempdir().expect("tempdir");
        let sqlite = crate::sqlite::SqliteStore::open(dir.path().join("auth.db"))
            .await
            .expect("sqlite store");
        let key = crate::upstream::encryption::load_key(&base64::Engine::encode(
            &base64::engine::general_purpose::STANDARD,
            [0_u8; 32],
        ))
        .expect("encryption key");
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "issuer": format!("{}/mcp", server.uri()),
                "authorization_endpoint": format!("{}/authorize", server.uri()),
                "token_endpoint": format!("{}/token", server.uri()),
                "code_challenge_methods_supported": ["S256"]
            })))
            .mount(&server)
            .await;
        let manager = UpstreamOauthManager::new(
            sqlite,
            key,
            UpstreamConfig {
                secret_env: Default::default(),
                display_name: None,
                lifecycle: None,
                enabled: true,
                name: "transport-parity".to_string(),
                url: Some(format!("{}/mcp", server.uri())),
                transport: None,
                socket_path: None,
                headers: Default::default(),
                headers_env: Default::default(),
                agent_host_url: None,
                command: None,
                args: vec![],
                bearer_token_env: None,
                env: Default::default(),
                proxy_resources: false,
                proxy_prompts: false,
                proxy_skills: false,
                proxy_apps: false,
                share_with_members: false,
                expose_tools: None,
                expose_resources: None,
                expose_prompts: None,
                expose_skills: None,
                code_mode_hint: None,
                oauth: Some(UpstreamOauthConfig {
                    mode: UpstreamOauthMode::AuthorizationCodePkce,
                    registration: UpstreamOauthRegistration::Preregistered {
                        client_id: "client-id".to_string(),
                        client_secret_env: None,
                    },
                    scopes: None,
                    credential: Default::default(),
                    additional_endpoint_origins: vec![],
                    prefer_client_metadata_document: None,
                }),
                imported_from: None,
                priority: 1.0,
            },
            "http://127.0.0.1:12345/auth/upstream/callback".to_string(),
        );

        let default_error = manager
            .build_auth_client("alice")
            .await
            .expect_err("default transport must require credentials");
        let supplied_error = manager
            .build_auth_client_with("alice", reqwest::Client::new())
            .await
            .expect_err("supplied transport must require credentials");

        assert_eq!(default_error.kind(), "oauth_needs_reauth");
        assert_eq!(supplied_error.kind(), default_error.kind());
    }

    #[tokio::test]
    async fn access_token_for_subject_never_crosses_subject_credentials() {
        let dir = tempfile::tempdir().expect("tempdir");
        let sqlite = crate::sqlite::SqliteStore::open(dir.path().join("auth.db"))
            .await
            .expect("sqlite store");
        let key = crate::upstream::encryption::load_key(&base64::Engine::encode(
            &base64::engine::general_purpose::STANDARD,
            [7_u8; 32],
        ))
        .expect("encryption key");
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "issuer": format!("{}/mcp", server.uri()),
                "authorization_endpoint": format!("{}/authorize", server.uri()),
                "token_endpoint": format!("{}/token", server.uri()),
                "code_challenge_methods_supported": ["S256"]
            })))
            .mount(&server)
            .await;
        let manager = UpstreamOauthManager::new(
            sqlite.clone(),
            key.clone(),
            UpstreamConfig {
                secret_env: Default::default(),
                display_name: None,
                lifecycle: None,
                enabled: true,
                name: "subject-openapi".to_string(),
                url: Some(format!("{}/mcp", server.uri())),
                transport: None,
                socket_path: None,
                headers: Default::default(),
                headers_env: Default::default(),
                agent_host_url: None,
                command: None,
                args: vec![],
                bearer_token_env: None,
                env: Default::default(),
                proxy_resources: false,
                proxy_prompts: false,
                proxy_skills: false,
                proxy_apps: false,
                share_with_members: false,
                expose_tools: None,
                expose_resources: None,
                expose_prompts: None,
                expose_skills: None,
                code_mode_hint: None,
                oauth: Some(UpstreamOauthConfig {
                    mode: UpstreamOauthMode::AuthorizationCodePkce,
                    registration: UpstreamOauthRegistration::Preregistered {
                        client_id: "client-id".to_string(),
                        client_secret_env: None,
                    },
                    scopes: None,
                    credential: Default::default(),
                    additional_endpoint_origins: vec![],
                    prefer_client_metadata_document: None,
                }),
                imported_from: None,
                priority: 1.0,
            },
            "http://127.0.0.1:12345/auth/upstream/callback".to_string(),
        );

        let now = crate::util::now_unix().max(0) as u64;
        for (subject, access) in [("alice", "alice-access"), ("bob", "bob-access")] {
            let mut token = OAuthTokenResponse::new(
                AccessToken::new(access.to_string()),
                BasicTokenType::Bearer,
                VendorExtraTokenFields::default(),
            );
            token.set_refresh_token(Some(RefreshToken::new(format!("{subject}-refresh"))));
            token.set_expires_in(Some(&std::time::Duration::from_hours(1)));
            let credentials =
                StoredCredentials::new("client-id".to_string(), Some(token), Vec::new(), Some(now))
                    .with_issuer(Some(format!("{}/mcp", server.uri())));
            CredentialStore::save(
                &SqliteCredentialStore::new(
                    sqlite.clone(),
                    key.clone(),
                    "subject-openapi",
                    subject,
                ),
                credentials,
            )
            .await
            .expect("save subject credential");
        }

        let alice = manager
            .access_token_for_subject("alice")
            .await
            .expect("alice token");
        let bob = manager
            .access_token_for_subject("bob")
            .await
            .expect("bob token");
        assert_eq!(alice, "alice-access");
        assert_eq!(bob, "bob-access");
        assert_ne!(alice, bob);
        assert_eq!(
            manager
                .access_token_for_subject("charlie")
                .await
                .unwrap_err()
                .kind(),
            "oauth_needs_reauth"
        );
    }

    #[tokio::test]
    async fn google_callback_saves_without_a_prior_credential_load() {
        let dir = tempfile::tempdir().expect("tempdir");
        let sqlite = crate::sqlite::SqliteStore::open_with_key(
            dir.path().join("auth.db"),
            Some(crate::at_rest::TokenEncryptionKey::from_passphrase(
                "manager-google-callback-test-key",
            )),
        )
        .await
        .expect("sqlite store");
        let now = crate::util::now_unix();
        sqlite
            .upsert_google_provider_token_bundle(crate::types::GoogleProviderCredentialUpdate {
                subject: "google-subject".to_string(),
                email: Some("admin@example.com".to_string()),
                client_id: "google-client".to_string(),
                granted_scopes: vec!["openid".to_string()],
                access_token: "access-token".to_string(),
                refresh_token: "refresh-token".to_string(),
                token_received_at: now,
                access_token_expires_at: now + 3600,
                issuer: Some("https://accounts.google.com".to_string()),
                refreshed: false,
                scope_upgraded: true,
            })
            .await
            .expect("insert credential");
        let original = sqlite
            .find_google_provider_credential("google-subject")
            .await
            .unwrap()
            .unwrap();
        let key = crate::upstream::encryption::load_key(&base64::Engine::encode(
            &base64::engine::general_purpose::STANDARD,
            [0_u8; 32],
        ))
        .expect("encryption key");
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/token"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "access_token": "callback-access",
                "refresh_token": "callback-refresh",
                "token_type": "Bearer",
                "expires_in": 3600
            })))
            .mount(&server)
            .await;
        let config: UpstreamConfig = serde_json::from_value(serde_json::json!({
            "name": "sheets",
            "url": format!("{}/mcp", server.uri()),
            "oauth": {
                "mode": "authorization_code_pkce",
                "registration": {"strategy": "preregistered", "client_id": "google-client"},
                "scopes": ["openid"],
                "credential": {"source": "google_provider", "account": "google-subject"}
            }
        }))
        .expect("upstream config");
        let manager = UpstreamOauthManager::new(
            sqlite.clone(),
            key,
            config,
            "http://127.0.0.1:12345/auth/upstream/callback".to_string(),
        );
        let metadata: AuthorizationMetadata = serde_json::from_value(serde_json::json!({
            "authorization_endpoint": "https://accounts.google.com/o/oauth2/v2/auth",
            "token_endpoint": format!("{}/token", server.uri()),
            "issuer": "https://accounts.google.com",
            "code_challenge_methods_supported": ["S256"]
        }))
        .expect("metadata");
        *manager.metadata_cache.write().await = Some(metadata);

        let begin = manager.begin_authorization("alice").await.unwrap();
        let state = url::Url::parse(&begin.authorization_url)
            .unwrap()
            .query_pairs()
            .find(|(name, _)| name == "state")
            .map(|(_, value)| value.into_owned())
            .expect("state parameter");
        manager
            .complete_authorization_callback("alice", "code", &state)
            .await
            .expect("callback must observe the revocation epoch before saving");

        let row = sqlite
            .find_google_provider_credential("google-subject")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(row.refresh_token, "callback-refresh");
        assert_eq!(row.generation, original.generation + 1);
    }

    #[tokio::test]
    async fn google_aliases_across_upstreams_share_one_token_exchange() {
        let dir = tempfile::tempdir().expect("tempdir");
        let sqlite = crate::sqlite::SqliteStore::open_with_key(
            dir.path().join("auth.db"),
            Some(crate::at_rest::TokenEncryptionKey::from_passphrase(
                "manager-google-refresh-test-key",
            )),
        )
        .await
        .expect("sqlite store");
        let now = crate::util::now_unix();
        sqlite
            .upsert_google_provider_token_bundle(crate::types::GoogleProviderCredentialUpdate {
                subject: "google-subject".to_string(),
                email: Some("admin@example.com".to_string()),
                client_id: "google-client".to_string(),
                granted_scopes: vec![
                    "openid".to_string(),
                    "email".to_string(),
                    "profile".to_string(),
                ],
                access_token: "access-token".to_string(),
                refresh_token: "refresh-token".to_string(),
                token_received_at: now,
                access_token_expires_at: now + 60,
                issuer: Some("https://accounts.google.com".to_string()),
                refreshed: false,
                scope_upgraded: true,
            })
            .await
            .expect("insert credential");
        let key = crate::upstream::encryption::load_key(&base64::Engine::encode(
            &base64::engine::general_purpose::STANDARD,
            [0_u8; 32],
        ))
        .expect("encryption key");
        let server = MockServer::start().await;
        let upstream_url = format!("{}/mcp", server.uri());
        let make_manager = |name: &str, account: &str| {
            UpstreamOauthManager::new(
                sqlite.clone(),
                key.clone(),
                UpstreamConfig {
                    secret_env: Default::default(),
                    enabled: true,
                    name: name.to_string(),
                    display_name: None,
                    lifecycle: None,
                    url: Some(upstream_url.clone()),
                    transport: None,
                    socket_path: None,
                    headers: Default::default(),
                    headers_env: Default::default(),
                    agent_host_url: None,
                    command: None,
                    args: vec![],
                    bearer_token_env: None,
                    env: Default::default(),
                    proxy_resources: false,
                    proxy_prompts: false,
                    proxy_skills: false,
                    proxy_apps: false,
                    share_with_members: false,
                    expose_tools: None,
                    expose_resources: None,
                    expose_prompts: None,
                    expose_skills: None,
                    code_mode_hint: None,
                    oauth: Some(UpstreamOauthConfig {
                        mode: UpstreamOauthMode::AuthorizationCodePkce,
                        registration: UpstreamOauthRegistration::Preregistered {
                            client_id: "google-client".to_string(),
                            client_secret_env: None,
                        },
                        scopes: Some(vec!["openid".to_string()]),
                        credential: UpstreamOauthCredentialSource::GoogleProvider {
                            account: Some(account.to_string()),
                        },
                        additional_endpoint_origins: vec![],
                        prefer_client_metadata_document: None,
                    }),
                    imported_from: None,
                    priority: 1.0,
                },
                "http://127.0.0.1:12345/auth/upstream/callback".to_string(),
            )
        };
        Mock::given(method("POST"))
            .and(path("/token"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_delay(std::time::Duration::from_millis(100))
                    .set_body_json(serde_json::json!({
                        "access_token": "refreshed-access",
                        "refresh_token": "rotated-refresh",
                        "token_type": "Bearer",
                        "expires_in": 3600
                    })),
            )
            .mount(&server)
            .await;
        let by_subject = make_manager("calendar", "google-subject");
        let by_email = make_manager("drive", "admin@example.com");
        let metadata: AuthorizationMetadata = serde_json::from_value(serde_json::json!({
            "authorization_endpoint": "https://accounts.google.com/o/oauth2/v2/auth",
            "token_endpoint": format!("{}/token", server.uri()),
            "issuer": "https://accounts.google.com",
            "code_challenge_methods_supported": ["S256"]
        }))
        .expect("metadata");
        *by_subject.metadata_cache.write().await = Some(metadata.clone());
        *by_email.metadata_cache.write().await = Some(metadata);

        let (subject_result, email_result) = tokio::join!(
            by_subject.refresh_auth_client_if_due("actor-a"),
            by_email.refresh_auth_client_if_due("actor-b")
        );
        let mut outcomes = [subject_result.unwrap(), email_result.unwrap()];
        outcomes.sort_unstable();
        assert_eq!(outcomes, [false, true]);
        let token_posts = server
            .received_requests()
            .await
            .unwrap()
            .into_iter()
            .filter(|request| request.method.as_str() == "POST" && request.url.path() == "/token")
            .count();
        assert_eq!(token_posts, 1);

        // Start another real refresh, then replace the credential while its
        // token POST is in flight. The stale response must fail its attempted
        // generation CAS and leave the replacement untouched.
        let current = sqlite
            .find_google_provider_credential("google-subject")
            .await
            .unwrap()
            .unwrap();
        let now = crate::util::now_unix();
        assert!(
            sqlite
                .replace_google_provider_token_bundle_if_generation(
                    crate::types::GoogleProviderCredentialUpdate {
                        subject: "google-subject".to_string(),
                        email: Some("admin@example.com".to_string()),
                        client_id: "google-client".to_string(),
                        granted_scopes: current.granted_scopes.clone(),
                        access_token: "due-access".to_string(),
                        refresh_token: "due-refresh".to_string(),
                        token_received_at: now,
                        access_token_expires_at: now + 60,
                        issuer: Some("https://accounts.google.com".to_string()),
                        refreshed: true,
                        scope_upgraded: false,
                    },
                    current.generation,
                    sqlite.google_provider_fence_epoch().await.unwrap(),
                )
                .await
                .unwrap()
        );
        let attempted = sqlite
            .find_google_provider_credential("google-subject")
            .await
            .unwrap()
            .unwrap();
        let refresh = tokio::spawn({
            let manager = by_subject.clone();
            async move { manager.refresh_auth_client_if_due("actor-a").await }
        });
        tokio::time::timeout(std::time::Duration::from_secs(2), async {
            loop {
                let posts = server
                    .received_requests()
                    .await
                    .unwrap()
                    .into_iter()
                    .filter(|request| {
                        request.method.as_str() == "POST" && request.url.path() == "/token"
                    })
                    .count();
                if posts >= 2 {
                    break;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("second token exchange started");
        assert!(
            sqlite
                .replace_google_provider_token_bundle_if_generation(
                    crate::types::GoogleProviderCredentialUpdate {
                        subject: "google-subject".to_string(),
                        email: Some("admin@example.com".to_string()),
                        client_id: "google-client".to_string(),
                        granted_scopes: attempted.granted_scopes,
                        access_token: "replacement-access".to_string(),
                        refresh_token: "replacement-refresh".to_string(),
                        token_received_at: now,
                        access_token_expires_at: now + 3600,
                        issuer: Some("https://accounts.google.com".to_string()),
                        refreshed: true,
                        scope_upgraded: false,
                    },
                    attempted.generation,
                    sqlite.google_provider_fence_epoch().await.unwrap(),
                )
                .await
                .unwrap()
        );
        assert!(refresh.await.unwrap().is_err());
        let replacement = sqlite
            .find_google_provider_credential("google-subject")
            .await
            .unwrap()
            .expect("replacement survives stale refresh response");
        assert_eq!(replacement.refresh_token, "replacement-refresh");
    }

    #[test]
    fn google_authorization_url_requests_offline_consent() {
        let url = "https://accounts.google.com/o/oauth2/v2/auth?response_type=code&state=abc";
        let updated = google_offline_access_url(url).expect("url");
        let parsed = url::Url::parse(&updated).expect("updated url parses");
        let params: std::collections::HashMap<_, _> = parsed.query_pairs().collect();

        assert_eq!(
            params.get("access_type").map(|v| v.as_ref()),
            Some("offline")
        );
        assert_eq!(params.get("prompt").map(|v| v.as_ref()), Some("consent"));
        assert_eq!(
            params.get("include_granted_scopes").map(|v| v.as_ref()),
            Some("true")
        );
        assert_eq!(params.get("state").map(|v| v.as_ref()), Some("abc"));
    }

    #[test]
    fn non_google_authorization_url_is_unchanged() {
        let url = "https://auth.example.test/authorize?response_type=code&state=abc";
        let updated = google_offline_access_url(url).expect("url");
        assert_eq!(updated, url);
    }

    #[test]
    fn existing_google_authorization_params_are_preserved() {
        let url = "https://accounts.google.com/o/oauth2/v2/auth?access_type=online&prompt=select_account&include_granted_scopes=false";
        let updated = google_offline_access_url(url).expect("url");
        let parsed = url::Url::parse(&updated).expect("updated url parses");
        let params: std::collections::HashMap<_, _> = parsed.query_pairs().collect();

        assert_eq!(
            params.get("access_type").map(|v| v.as_ref()),
            Some("online")
        );
        assert_eq!(
            params.get("prompt").map(|v| v.as_ref()),
            Some("select_account")
        );
        assert_eq!(
            params.get("include_granted_scopes").map(|v| v.as_ref()),
            Some("false")
        );
    }

    #[test]
    fn pkce_validation_accepts_advertised_s256() {
        assert!(UpstreamOauthManager::verify_s256(&Some(vec!["S256".to_string()])).is_ok());
    }

    #[test]
    fn pkce_validation_rejects_advertised_non_s256_methods() {
        let error = UpstreamOauthManager::verify_s256(&Some(vec!["plain".to_string()]))
            .expect_err("plain PKCE must be refused");
        assert_eq!(error.kind(), "oauth_unsupported_method");
    }

    #[test]
    fn pkce_validation_rejects_missing_method_metadata() {
        let error = UpstreamOauthManager::verify_s256(&None)
            .expect_err("missing PKCE metadata must be refused");
        assert_eq!(error.kind(), "oauth_unsupported_method");
    }
}

#[cfg(all(test, feature = "http-axum"))]
#[path = "manager/mcp_team_issuer_tests.rs"]
mod mcp_team_issuer_tests;

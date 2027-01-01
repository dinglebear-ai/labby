//! SQLite-backed rmcp `CredentialStore` and `StateStore` adapters.
//!
//! Both adapters are per-`(upstream_name, subject)` — construct a fresh pair for each
//! upstream × subject combination.  The underlying `SqliteStore` is `Clone` so the
//! shared connection pool is cheap to duplicate.
//!
//! # OAuth state ordering
//!
//! `StateStore::load` is deliberately non-consuming. rmcp loads callback state,
//! validates RFC 9207 issuer, and only then calls `StateStore::delete`. The delete
//! is the one-time consume point, so malformed callbacks cannot burn a legitimate
//! PKCE flow while successful callbacks still reject replay.
//!
//! # Lifetime pattern
//!
//! `#[async_trait]` expands `async fn foo(&self)` to a two-lifetime form:
//! `fn foo<'life0, 'async_trait>(&'life0 self) where 'life0: 'async_trait, Self: 'async_trait`.
//! All method impls below match that exact pattern without importing the `async-trait` crate.

use std::future::Future;
use std::pin::Pin;

use oauth2::{CsrfToken, PkceCodeVerifier, TokenResponse as _};
use rmcp::transport::auth::{
    AuthError, CredentialRefreshGuard, CredentialStore, StateStore, StoredAuthorizationState,
    StoredCredentials,
};
use rmcp_client as rmcp;

use crate::sqlite::SqliteStore;
use crate::types::{UpstreamOauthCredentialRow, UpstreamOauthStateRow};
use crate::upstream::encryption::{self, EncryptionKey};

fn credential_aad(upstream_name: &str, subject: &str, client_id: &str) -> Vec<u8> {
    format!("upstream={upstream_name}\0subject={subject}\0client_id={client_id}").into_bytes()
}

fn now_unix() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64
}

/// Per-`(upstream_name, subject)` credential store backed by SQLite.
///
/// Tokens are encrypted at rest with ChaCha20-Poly1305.  Decryption failure
/// surfaces as `AuthError::AuthorizationRequired` so callers re-initiate the
/// authorization flow rather than hard-failing.
pub struct SqliteCredentialStore {
    store: SqliteStore,
    key: EncryptionKey,
    upstream_name: String,
    subject: String,
    // rmcp serializes a client's load/refresh/save through its manager mutex.
    // Separate managers retain independent observations of the durable row.
    loaded_blob: std::sync::Mutex<Option<Vec<u8>>>,
    refresh_rejection_handler: Option<super::manager::OauthRefreshRejectionHandler>,
    grant_binding: Option<Option<String>>,
    grant_publication_policy: Option<super::manager::GrantPublicationPolicy>,
}

impl SqliteCredentialStore {
    pub fn new(
        store: SqliteStore,
        key: EncryptionKey,
        upstream_name: impl Into<String>,
        subject: impl Into<String>,
    ) -> Self {
        Self {
            store,
            key,
            upstream_name: upstream_name.into(),
            subject: subject.into(),
            loaded_blob: std::sync::Mutex::new(None),
            refresh_rejection_handler: None,
            grant_binding: None,
            grant_publication_policy: None,
        }
    }
    pub(crate) fn with_grant_publication_policy(
        mut self,
        policy: super::manager::GrantPublicationPolicy,
    ) -> Self {
        self.grant_publication_policy = Some(policy);
        self
    }

    /// Let requests find the key of a token that the server bound to one.
    fn remember_binding(&self, credentials: &StoredCredentials) {
        if let Some(token) = &credentials.token_response {
            super::dpop::remember(&self.key, &self.upstream_name, &self.subject, token);
        }
    }

    /// Restrict runtime loads to one grant configuration; `None` selects legacy PKCE.
    #[must_use]
    pub fn with_grant_binding(mut self, binding: Option<String>) -> Self {
        self.grant_binding = Some(binding);
        self
    }

    /// Notify the host only when this adapter removes a rejected generation.
    #[must_use]
    pub fn with_refresh_rejection_handler(
        mut self,
        handler: super::manager::OauthRefreshRejectionHandler,
    ) -> Self {
        self.refresh_rejection_handler = Some(handler);
        self
    }
}

impl CredentialStore for SqliteCredentialStore {
    fn load<'life0, 'async_trait>(
        &'life0 self,
    ) -> Pin<
        Box<
            dyn Future<Output = Result<Option<StoredCredentials>, AuthError>> + Send + 'async_trait,
        >,
    >
    where
        'life0: 'async_trait,
        Self: 'async_trait,
    {
        Box::pin(async move {
            let row = self
                .store
                .find_upstream_oauth_credentials(&self.upstream_name, &self.subject)
                .await
                .map_err(|e| AuthError::InternalError(e.to_string()))?;

            let Some(row) = row else {
                return Ok(None);
            };

            let aad = credential_aad(&row.upstream_name, &row.subject, &row.client_id);
            let plaintext =
                encryption::open_with_aad(&self.key, &row.token_blob, &row.token_blob_nonce, &aad)
                    .map_err(|_| AuthError::AuthorizationRequired)?;

            let creds: StoredCredentials = serde_json::from_slice(&plaintext)
                .map_err(|e| AuthError::InternalError(format!("deserialize credentials: {e}")))?;

            *self
                .loaded_blob
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(row.token_blob);
            if let Some(required) = &self.grant_binding {
                let marker = creds
                    .token_response
                    .as_ref()
                    .and_then(|token| token.extra_fields().0.get("_labby_grant_binding"));
                let matches = match required {
                    Some(expected) => {
                        marker.and_then(serde_json::Value::as_str) == Some(expected.as_str())
                    }
                    None => marker.is_none(),
                };
                if !matches {
                    return Ok(None);
                }
            }
            self.remember_binding(&creds);
            Ok(Some(creds))
        })
    }

    fn save<'life0, 'async_trait>(
        &'life0 self,
        mut credentials: StoredCredentials,
    ) -> Pin<Box<dyn Future<Output = Result<(), AuthError>> + Send + 'async_trait>>
    where
        'life0: 'async_trait,
        Self: 'async_trait,
    {
        Box::pin(async move {
            if let Some(binding) = &self.grant_binding {
                let token = credentials
                    .token_response
                    .as_mut()
                    .ok_or(AuthError::AuthorizationRequired)?;
                if binding.is_some() && token.expires_in().is_none_or(|expiry| expiry.is_zero()) {
                    return Err(AuthError::CredentialStoreError(
                        "unattended OAuth response requires positive expires_in".into(),
                    ));
                }
                let mut extra = token.extra_fields().clone();
                match binding {
                    Some(binding) => {
                        extra.0.insert(
                            "_labby_grant_binding".into(),
                            serde_json::Value::String(binding.clone()),
                        );
                    }
                    None => {
                        extra.0.remove("_labby_grant_binding");
                    }
                }
                token.set_extra_fields(extra);
            }
            let token_received_at = credentials
                .token_received_at
                .map(|t| t as i64)
                .unwrap_or_else(now_unix);

            let (access_token_expires_at, refresh_token_present) =
                if let Some(ref token) = credentials.token_response {
                    let expires_in = token.expires_in().map(|d| d.as_secs()).unwrap_or(3600) as i64;
                    (
                        token_received_at + expires_in,
                        token.refresh_token().is_some(),
                    )
                } else {
                    (0, false)
                };

            let granted_scopes_json = serde_json::to_string(&credentials.granted_scopes)
                .map_err(|e| AuthError::InternalError(format!("serialize scopes: {e}")))?;

            let plaintext = serde_json::to_vec(&credentials)
                .map_err(|e| AuthError::InternalError(format!("serialize credentials: {e}")))?;

            let aad = credential_aad(&self.upstream_name, &self.subject, &credentials.client_id);
            let (token_blob, token_blob_nonce) =
                encryption::seal_with_aad(&self.key, &plaintext, &aad)
                    .map_err(|e| AuthError::InternalError(format!("encrypt credentials: {e}")))?;

            let row = UpstreamOauthCredentialRow {
                upstream_name: self.upstream_name.clone(),
                subject: self.subject.clone(),
                client_id: credentials.client_id.clone(),
                granted_scopes_json,
                token_blob,
                token_blob_nonce,
                token_received_at,
                access_token_expires_at,
                refresh_token_present,
            };

            // Only persistence owns this reader. Provider I/O runs before it,
            // so credential writers can revoke an in-flight grant immediately.
            let _publication = match &self.grant_publication_policy {
                Some(policy) => {
                    // A checked RPC may already own a reader. Never queue a
                    // nested reader behind a waiting credential writer.
                    let reader = policy
                        .barrier
                        .try_read()
                        .map_err(|_| AuthError::AuthorizationRequired)?;
                    if !policy.epoch.is_current() {
                        return Err(AuthError::AuthorizationRequired);
                    }
                    Some(reader)
                }
                None => None,
            };
            let expected = self
                .loaded_blob
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clone();
            let next_blob = row.token_blob.clone();
            if let Some(expected) = expected {
                let replaced = self
                    .store
                    .replace_upstream_oauth_credentials_if_current(row, expected)
                    .await
                    .map_err(|e| AuthError::InternalError(e.to_string()))?;
                if !replaced {
                    return Err(AuthError::AuthorizationRequired);
                }
            } else if self.grant_binding.as_ref().is_some_and(Option::is_some) {
                let inserted = self
                    .store
                    .insert_upstream_oauth_credentials_if_absent(row)
                    .await
                    .map_err(|_| {
                        AuthError::CredentialStoreError("insert unattended credential".into())
                    })?;
                if !inserted {
                    return Err(AuthError::AuthorizationRequired);
                }
            } else {
                // A freshly admitted authorization code exchange has no loaded
                // refresh authority and intentionally installs a new grant.
                self.store
                    .upsert_upstream_oauth_credentials(row)
                    .await
                    .map_err(|e| AuthError::InternalError(e.to_string()))?;
            }
            *self
                .loaded_blob
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(next_blob);
            self.remember_binding(&credentials);
            Ok(())
        })
    }

    fn clear<'life0, 'async_trait>(
        &'life0 self,
    ) -> Pin<Box<dyn Future<Output = Result<(), AuthError>> + Send + 'async_trait>>
    where
        'life0: 'async_trait,
        Self: 'async_trait,
    {
        // rmcp clears the store only when it discards loaded credentials,
        // for example because they record no issuer or another authorization
        // server (rmcp #1677). That revokes the cached runtime authority just
        // as a rejected refresh does, so fence it the same way. Delete only
        // the row that was loaded, so a newer authorization survives.
        Box::pin(async move {
            let loaded = self
                .loaded_blob
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clone();
            let Some(loaded) = loaded else {
                return self
                    .store
                    .delete_upstream_oauth_credentials(&self.upstream_name, &self.subject)
                    .await
                    .map_err(|e| AuthError::InternalError(e.to_string()));
            };
            let invalidated = self
                .store
                .delete_upstream_oauth_credentials_if_current(
                    &self.upstream_name,
                    &self.subject,
                    loaded,
                )
                .await
                .map_err(|_| {
                    AuthError::CredentialStoreError("remove discarded upstream credential".into())
                })?;
            if invalidated && let Some(handler) = &self.refresh_rejection_handler {
                handler(None);
            }
            Ok(())
        })
    }

    fn on_refresh_token_rejected<'life0, 'life1, 'async_trait>(
        &'life0 self,
        _credentials: &'life1 StoredCredentials,
    ) -> Pin<Box<dyn Future<Output = Result<(), AuthError>> + Send + 'async_trait>>
    where
        'life0: 'async_trait,
        'life1: 'async_trait,
        Self: 'async_trait,
    {
        Box::pin(async move {
            let expected = self
                .loaded_blob
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clone();
            let Some(expected) = expected else {
                return Ok(());
            };
            let invalidated = self
                .store
                .delete_upstream_oauth_credentials_if_current(
                    &self.upstream_name,
                    &self.subject,
                    expected,
                )
                .await
                .map_err(|_| {
                    AuthError::CredentialStoreError("remove rejected upstream credential".into())
                })?;
            if invalidated && let Some(handler) = &self.refresh_rejection_handler {
                handler(None);
            }
            Ok(())
        })
    }

    fn acquire_refresh_guard<'life0, 'async_trait>(
        &'life0 self,
    ) -> Pin<
        Box<
            dyn Future<Output = Result<Option<CredentialRefreshGuard>, AuthError>>
                + Send
                + 'async_trait,
        >,
    >
    where
        'life0: 'async_trait,
        Self: 'async_trait,
    {
        Box::pin(async move {
            let identity = format!("dedicated:{}:{}", self.upstream_name, self.subject);
            let guard = super::google_store::refresh_operation_lock(&identity)
                .lock_owned()
                .await;
            Ok(Some(CredentialRefreshGuard::new(guard)))
        })
    }
}

/// Per-`(upstream_name, subject)` state store backed by SQLite.
///
/// `load` reads without consuming so rmcp can validate callback issuer first.
/// `delete` is the scoped one-time consume point after validation succeeds.
pub struct SqliteStateStore {
    store: SqliteStore,
    upstream_name: String,
    subject: String,
}

impl SqliteStateStore {
    pub fn new(
        store: SqliteStore,
        upstream_name: impl Into<String>,
        subject: impl Into<String>,
    ) -> Self {
        Self {
            store,
            upstream_name: upstream_name.into(),
            subject: subject.into(),
        }
    }
}

/// TTL for pending authorization state (5 minutes).
pub(super) const STATE_TTL_SECS: i64 = 300;

impl StateStore for SqliteStateStore {
    fn save<'life0, 'life1, 'async_trait>(
        &'life0 self,
        csrf_token: &'life1 str,
        state: StoredAuthorizationState,
    ) -> Pin<Box<dyn Future<Output = Result<(), AuthError>> + Send + 'async_trait>>
    where
        'life0: 'async_trait,
        'life1: 'async_trait,
        Self: 'async_trait,
    {
        Box::pin(async move {
            let created_at = i64::try_from(state.created_at).map_err(|_| {
                AuthError::InternalError(
                    "authorization state timestamp exceeds SQLite range".to_string(),
                )
            })?;
            let expected_issuer = state.expected_issuer.clone();
            let require_issuer = state.require_issuer;
            let row = UpstreamOauthStateRow {
                upstream_name: self.upstream_name.clone(),
                subject: self.subject.clone(),
                csrf_token: csrf_token.to_string(),
                pkce_verifier: state.pkce_verifier,
                expected_issuer,
                require_issuer,
                requested_scopes: state.requested_scopes,
                token_endpoint: state.token_endpoint,
                redirect_uri: state.redirect_uri,
                created_at,
                expires_at: created_at.saturating_add(STATE_TTL_SECS),
            };
            self.store
                .save_upstream_oauth_state(row)
                .await
                .map_err(|e| AuthError::InternalError(e.to_string()))
        })
    }

    fn load<'life0, 'life1, 'async_trait>(
        &'life0 self,
        csrf_token: &'life1 str,
    ) -> Pin<
        Box<
            dyn Future<Output = Result<Option<StoredAuthorizationState>, AuthError>>
                + Send
                + 'async_trait,
        >,
    >
    where
        'life0: 'async_trait,
        'life1: 'async_trait,
        Self: 'async_trait,
    {
        Box::pin(async move {
            let now = now_unix();
            let row = self
                .store
                .load_upstream_oauth_state(&self.upstream_name, &self.subject, csrf_token, now)
                .await
                .map_err(|e| AuthError::InternalError(e.to_string()))?;

            row.map(|r| {
                let created_at = u64::try_from(r.created_at).map_err(|_| {
                    AuthError::InternalError(
                        "persisted authorization state has a negative created_at".to_string(),
                    )
                })?;
                if r.require_issuer && r.expected_issuer.is_none() {
                    return Err(AuthError::AuthorizationFailed(
                        "persisted authorization state requires a missing issuer".to_string(),
                    ));
                }
                let pkce_verifier = PkceCodeVerifier::new(r.pkce_verifier);
                let csrf_token = CsrfToken::new(r.csrf_token);
                let mut state = StoredAuthorizationState::new_with_expected_issuer(
                    &pkce_verifier,
                    &csrf_token,
                    r.expected_issuer,
                    r.require_issuer,
                );
                state.created_at = created_at;
                state.requested_scopes = r.requested_scopes;
                state.token_endpoint = r.token_endpoint;
                state.redirect_uri = r.redirect_uri;
                Ok(Some(state))
            })
            .unwrap_or(Ok(None))
        })
    }

    fn delete<'life0, 'life1, 'async_trait>(
        &'life0 self,
        csrf_token: &'life1 str,
    ) -> Pin<Box<dyn Future<Output = Result<(), AuthError>> + Send + 'async_trait>>
    where
        'life0: 'async_trait,
        'life1: 'async_trait,
        Self: 'async_trait,
    {
        Box::pin(async move {
            self.store
                .delete_upstream_oauth_state_for_owner(
                    &self.upstream_name,
                    &self.subject,
                    csrf_token,
                )
                .await
                .map_err(|e| AuthError::InternalError(e.to_string()))
        })
    }
}

// ── T10: OAuth callback/state error-path tests ────────────────────────────────
//
// Verify that the `SqliteStateStore` adapter correctly rejects unknown,
// replayed (already-consumed), and expired state tokens.  These paths were
// previously un-asserted at the adapter layer; the underlying `SqliteStore`
// primitive is tested in `labby-auth/src/sqlite.rs` but those tests exercise the
// raw SQL, not the rmcp `StateStore` adapter behaviour.

#[cfg(test)]
mod tests {
    use oauth2::{CsrfToken, PkceCodeVerifier};
    use rmcp_client::transport::auth::{CredentialStore, StateStore, StoredAuthorizationState};

    use super::{SqliteCredentialStore, SqliteStateStore};

    /// Open a disposable in-memory SQLite store for testing.
    async fn temp_store() -> crate::sqlite::SqliteStore {
        let path = tempfile::tempdir()
            .expect("tempdir")
            .keep()
            .join("upstream_oauth_test.db");
        crate::sqlite::SqliteStore::open(path)
            .await
            .expect("open test store")
    }

    fn make_state_store(
        store: crate::sqlite::SqliteStore,
        upstream: &str,
        subject: &str,
    ) -> SqliteStateStore {
        SqliteStateStore::new(store, upstream, subject)
    }

    fn make_credential_store(
        store: crate::sqlite::SqliteStore,
        upstream: &str,
        subject: &str,
    ) -> SqliteCredentialStore {
        let key =
            crate::upstream::encryption::load_key("AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=")
                .expect("test key");
        SqliteCredentialStore::new(store, key, upstream, subject)
    }

    #[tokio::test]
    async fn credential_refresh_guards_share_exact_upstream_subject_identity() {
        let sqlite = temp_store().await;
        let first = make_credential_store(sqlite.clone(), "calendar", "alice");
        let same = make_credential_store(sqlite.clone(), "calendar", "alice");
        let different = make_credential_store(sqlite, "drive", "alice");

        let first_guard = CredentialStore::acquire_refresh_guard(&first)
            .await
            .unwrap()
            .unwrap();
        assert!(
            tokio::time::timeout(
                std::time::Duration::from_millis(50),
                CredentialStore::acquire_refresh_guard(&same),
            )
            .await
            .is_err()
        );
        let different_guard = tokio::time::timeout(
            std::time::Duration::from_secs(2),
            CredentialStore::acquire_refresh_guard(&different),
        )
        .await
        .expect("different dedicated credential must not wait")
        .unwrap()
        .unwrap();
        drop(different_guard);
        drop(first_guard);
    }

    fn sample_stored_state(csrf: &str) -> StoredAuthorizationState {
        StoredAuthorizationState::new(
            &PkceCodeVerifier::new("verifier-value".to_string()),
            &CsrfToken::new(csrf.to_string()),
        )
    }

    /// Loading a state token that was never saved returns `None`.
    #[tokio::test]
    async fn unknown_state_returns_none() {
        let store = make_state_store(temp_store().await, "acme", "alice");
        let result = store
            .load("nonexistent-csrf")
            .await
            .expect("load should not error");
        assert!(result.is_none(), "unknown state token must return None");
    }

    /// Loading state is non-consuming so rmcp can validate RFC 9207 issuer
    /// before committing the one-time callback state. Deletion is the consume
    /// point: after it succeeds, replay must fail closed.
    #[tokio::test]
    async fn state_is_consumed_only_by_delete() {
        let sqlite = temp_store().await;
        let store = make_state_store(sqlite, "acme", "alice");
        let csrf = "csrf-replay-test";

        store
            .save(csrf, sample_stored_state(csrf))
            .await
            .expect("save should succeed");

        let first = store.load(csrf).await.expect("first load should not error");
        assert!(first.is_some(), "first load must return the stored state");

        let second = store
            .load(csrf)
            .await
            .expect("validation-time reload should not error");
        assert!(
            second.is_some(),
            "load must not consume state before issuer validation"
        );

        store
            .delete(csrf)
            .await
            .expect("delete should consume state");

        let replay = store
            .load(csrf)
            .await
            .expect("replay load should not error");
        assert!(replay.is_none(), "deleted state must reject replay");
    }

    #[tokio::test]
    async fn authorization_state_round_trips_everything_rmcp_checks() {
        let store = make_state_store(temp_store().await, "acme", "alice");
        let csrf = "issuer-bound-state";
        let mut state = StoredAuthorizationState::new_with_expected_issuer(
            &PkceCodeVerifier::new("verifier-value".to_string()),
            &CsrfToken::new(csrf.to_string()),
            Some("https://auth.example/tenant".to_string()),
            true,
        )
        .with_requested_scopes(vec!["mcp:read".to_string(), "mcp:write".to_string()]);

        state.token_endpoint = Some("https://auth.example/token".to_string());
        state.redirect_uri = Some("https://lab.example/callback".to_string());
        // The next field rmcp adds must fail here, not at someone's sign-in.
        let saved = serde_json::to_value(&state).unwrap();

        store.save(csrf, state).await.unwrap();
        let loaded = store.load(csrf).await.unwrap().unwrap();
        assert_eq!(serde_json::to_value(&loaded).unwrap(), saved);
        assert_eq!(
            loaded.expected_issuer.as_deref(),
            Some("https://auth.example/tenant")
        );
        assert!(loaded.require_issuer);
        assert_eq!(loaded.requested_scopes, ["mcp:read", "mcp:write"]);
    }

    #[tokio::test]
    async fn corrupt_required_issuer_state_is_rejected_instead_of_panicking() {
        use crate::types::UpstreamOauthStateRow;

        let sqlite = temp_store().await;
        let now = super::now_unix();
        sqlite
            .save_upstream_oauth_state(UpstreamOauthStateRow {
                upstream_name: "acme".to_string(),
                subject: "alice".to_string(),
                csrf_token: "csrf-corrupt".to_string(),
                pkce_verifier: "verifier".to_string(),
                expected_issuer: None,
                require_issuer: true,
                requested_scopes: vec!["mcp:read".to_string()],
                token_endpoint: None,
                redirect_uri: None,
                created_at: now,
                expires_at: now + 300,
            })
            .await
            .expect("save corrupt row");

        let store = make_state_store(sqlite, "acme", "alice");
        let error = store.load("csrf-corrupt").await.unwrap_err();
        assert!(matches!(
            error,
            rmcp_client::transport::auth::AuthError::AuthorizationFailed(_)
        ));
    }

    /// Loading a state token whose TTL has expired returns `None`.
    ///
    /// The underlying `take_upstream_oauth_state` query filters by `expires_at`,
    /// so an expired row is treated the same as a missing row.  We simulate this
    /// by writing a row with `expires_at = now - 1` directly via the raw store.
    #[tokio::test]
    async fn expired_state_is_rejected() {
        use crate::types::UpstreamOauthStateRow;

        let sqlite = temp_store().await;

        // Insert an already-expired row directly (bypassing the adapter's TTL).
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs() as i64;
        let row = UpstreamOauthStateRow {
            upstream_name: "acme".to_string(),
            subject: "alice".to_string(),
            csrf_token: "csrf-expired".to_string(),
            pkce_verifier: "verifier".to_string(),
            expected_issuer: None,
            require_issuer: false,
            requested_scopes: Vec::new(),
            token_endpoint: None,
            redirect_uri: None,
            created_at: now - 400,
            expires_at: now - 1, // already expired
        };
        sqlite
            .save_upstream_oauth_state(row)
            .await
            .expect("save expired row");

        // The adapter must refuse to return an expired state.
        let store = make_state_store(sqlite, "acme", "alice");
        let result = store
            .load("csrf-expired")
            .await
            .expect("load should not error on expired state");
        assert!(
            result.is_none(),
            "expired state token must return None, not the stored state"
        );
    }
}

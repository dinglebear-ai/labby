//! Store helpers that only tests use. Each writes or reads one row on its own,
//! outside the transactions the running service uses, so builds of
//! the `product` feature set leave this module out.

use super::google_credentials::{encrypt_google_token, normalize_scopes};
use super::*;
use crate::at_rest::{maybe_encrypt, require_encrypt};
use crate::types::{GoogleProviderCredentialUpdate, RefreshTokenRow, UpstreamOauthStateRow};

impl SqliteStore {
    pub async fn insert_authorization_request(
        &self,
        request: AuthorizationRequestRow,
    ) -> Result<(), AuthError> {
        self.with_conn(move |conn| {
            conn.execute(
                "INSERT INTO authorization_requests (
                    state, client_id, redirect_uri, client_state, resource, scope, provider_code_verifier,
                    code_challenge, code_challenge_method, created_at, expires_at, native_poll_token_hash,
                    provider, identity_issuer, provider_generation
                 ) SELECT ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, provider, issuer, generation
                     FROM inbound_identity_provider WHERE singleton = 1",
                params![
                    request.state,
                    request.client_id,
                    request.redirect_uri,
                    request.client_state,
                    request.resource,
                    request.scope,
                    request.provider_code_verifier,
                    request.code_challenge,
                    request.code_challenge_method,
                    request.created_at,
                    request.expires_at,
                    request.native_poll_token_hash,
                ],
            )
            .map_err(sqlite_error)?;
            Ok(())
        })
        .await
    }

    pub async fn take_authorization_request(
        &self,
        state: &str,
    ) -> Result<AuthorizationRequestRow, AuthError> {
        let state = state.to_string();
        let now = now_unix();
        self.with_conn(move |conn| {
            conn.query_row(
                "DELETE FROM authorization_requests
                 WHERE state = ?1
                   AND expires_at > ?2
                   AND provider_generation = (SELECT generation FROM inbound_identity_provider WHERE singleton = 1)
                 RETURNING state, client_id, redirect_uri, client_state, scope, provider_code_verifier,
                           code_challenge, code_challenge_method, created_at, expires_at, resource,
                           native_poll_token_hash",
                params![state, now],
                row_to_authorization_request,
            )
            .map_err(|error| match error {
                rusqlite::Error::QueryReturnedNoRows => AuthError::InvalidGrant(
                    "authorization state is missing, expired, or already used".to_string(),
                ),
                other => sqlite_error(other),
            })
        })
        .await
    }

    pub async fn insert_auth_code(&self, code: AuthorizationCodeRow) -> Result<(), AuthError> {
        self.with_conn(move |conn| {
            conn.execute(
                "INSERT INTO authorization_codes (
                    code, client_id, subject, redirect_uri, resource, scope,
                    code_challenge, code_challenge_method, provider_refresh_token,
                    created_at, expires_at, identity_issuer, provider_generation
                 ) SELECT ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, issuer, generation
                     FROM inbound_identity_provider WHERE singleton = 1",
                params![
                    code.code,
                    code.client_id,
                    code.subject,
                    code.redirect_uri,
                    code.resource,
                    code.scope,
                    code.code_challenge,
                    code.code_challenge_method,
                    code.provider_refresh_token,
                    code.created_at,
                    code.expires_at,
                ],
            )
            .map_err(sqlite_error)?;
            Ok(())
        })
        .await
    }

    /// Atomically verify every grant-bound authorization-code attribute and
    /// consume the code only when all of them match.
    pub async fn redeem_verified_auth_code(
        &self,
        code: &str,
        client_id: &str,
        redirect_uri: &str,
        resource: Option<&str>,
        code_challenge: &str,
        code_challenge_method: &str,
    ) -> Result<AuthorizationCodeRow, AuthError> {
        let code = code.to_string();
        let client_id = client_id.to_string();
        let redirect_uri = redirect_uri.to_string();
        let resource = resource.map(str::to_string);
        let code_challenge = code_challenge.to_string();
        let code_challenge_method = code_challenge_method.to_string();
        let now = now_unix();
        self.with_conn(move |conn| {
            conn.query_row(
                "DELETE FROM authorization_codes
                 WHERE code = ?1
                   AND expires_at > ?2
                   AND provider_generation = (SELECT generation FROM inbound_identity_provider WHERE singleton = 1)
                   AND client_id = ?3
                   AND redirect_uri = ?4
                   AND (?5 IS NULL OR resource = ?5)
                   AND code_challenge = ?6
                   AND code_challenge_method = ?7
                 RETURNING code, client_id, subject, redirect_uri, scope,
                           code_challenge, code_challenge_method, provider_refresh_token,
                           created_at, expires_at, resource",
                params![
                    code,
                    now,
                    client_id,
                    redirect_uri,
                    resource,
                    code_challenge,
                    code_challenge_method,
                ],
                row_to_authorization_code,
            )
            .map_err(|error| match error {
                rusqlite::Error::QueryReturnedNoRows => AuthError::InvalidGrant(
                    "authorization code is missing, expired, already redeemed, or does not match the grant"
                        .to_string(),
                ),
                other => sqlite_error(other),
            })
        })
        .await
    }

    pub async fn execute_test_statement(&self, sql: &str) -> Result<(), AuthError> {
        let sql = sql.to_string();
        self.with_conn(move |conn| conn.execute_batch(&sql).map_err(sqlite_error))
            .await
    }

    pub async fn insert_browser_login_state(
        &self,
        login: BrowserLoginStateRow,
    ) -> Result<(), AuthError> {
        self.with_conn(move |conn| {
            conn.execute(
                "INSERT INTO browser_login_states (
                    state, return_to, provider_code_verifier, created_at, expires_at,
                    provider, identity_issuer, provider_generation
                 ) SELECT ?1, ?2, ?3, ?4, ?5, provider, issuer, generation
                     FROM inbound_identity_provider WHERE singleton = 1",
                params![
                    login.state,
                    login.return_to,
                    login.provider_code_verifier,
                    login.created_at,
                    login.expires_at,
                ],
            )
            .map_err(sqlite_error)?;
            Ok(())
        })
        .await
    }

    pub async fn take_browser_login_state(
        &self,
        state: &str,
    ) -> Result<Option<BrowserLoginStateRow>, AuthError> {
        let state = state.to_string();
        let now = now_unix();
        self.with_conn(move |conn| {
            conn.query_row(
                "DELETE FROM browser_login_states
                 WHERE state = ?1
                   AND expires_at > ?2
                   AND provider_generation = (SELECT generation FROM inbound_identity_provider WHERE singleton = 1)
                 RETURNING state, return_to, provider_code_verifier, created_at, expires_at",
                params![state, now],
                row_to_browser_login_state,
            )
            .optional()
            .map_err(sqlite_error)
        })
        .await
    }

    /// Store a native-flow authorization code keyed by a polling-token hash, for the
    /// polling native client to retrieve via `take_native_authorization_result`.
    ///
    /// Last-write-wins on an effectively impossible token-hash collision: each row is
    /// single-use (deleted on first successful poll), so overwriting with the
    /// newest code is correct — silently dropping the newest code instead
    /// (`DO NOTHING`) would leave the polling client hung until the row's TTL
    /// expires, with no error surfaced anywhere.
    pub async fn insert_native_authorization_result(
        &self,
        result: NativeAuthorizationResultRow,
    ) -> Result<(), AuthError> {
        self.with_conn(move |conn| {
            conn.execute(
                "INSERT INTO native_authorization_results
                    (poll_token_hash, code, created_at, expires_at, provider_generation)
                 SELECT ?1, ?2, ?3, ?4, generation
                   FROM inbound_identity_provider WHERE singleton = 1
                 ON CONFLICT(poll_token_hash) DO UPDATE SET
                    code = excluded.code,
                    created_at = excluded.created_at,
                    expires_at = excluded.expires_at,
                    provider_generation = excluded.provider_generation",
                params![
                    result.poll_token_hash,
                    result.code,
                    result.created_at,
                    result.expires_at,
                ],
            )
            .map_err(sqlite_error)?;
            Ok(())
        })
        .await
    }

    /// Persist a verified Google token bundle in the central broker row.
    ///
    /// Both access and refresh tokens are encrypted at rest. Every successful
    /// write advances `generation`, which makes terminal invalidation safe when
    /// refreshes and scope upgrades race.
    pub async fn upsert_google_provider_token_bundle(
        &self,
        update: GoogleProviderCredentialUpdate,
    ) -> Result<(), AuthError> {
        let GoogleProviderCredentialUpdate {
            subject,
            email,
            client_id,
            granted_scopes,
            access_token,
            refresh_token,
            token_received_at,
            access_token_expires_at,
            issuer,
            refreshed,
            scope_upgraded,
        } = update;
        let email = email
            .map(|value| value.trim().to_ascii_lowercase())
            .filter(|value| !value.is_empty());
        let granted_scopes = normalize_scopes(&granted_scopes);
        let granted_scopes_json = serde_json::to_string(&granted_scopes)
            .map_err(|error| AuthError::Storage(format!("serialize Google scopes: {error}")))?;
        let encrypted_access_token = encrypt_google_token(
            self.enc_key.as_deref(),
            &access_token,
            &subject,
            &client_id,
            "access",
        )?;
        let encrypted_refresh_token = encrypt_google_token(
            self.enc_key.as_deref(),
            &refresh_token,
            &subject,
            &client_id,
            "refresh",
        )?;
        let now = now_unix();
        let refreshed = i64::from(refreshed);
        let scope_upgraded = i64::from(scope_upgraded);

        self.with_conn(move |conn| {
            conn.execute(
                "INSERT INTO google_provider_credentials (
                    subject, email, client_id, granted_scopes_json, access_token,
                    refresh_token, token_received_at, access_token_expires_at, issuer,
                    last_refresh_at, last_scope_upgrade_at, generation, created_at, updated_at
                 ) VALUES (
                    ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9,
                    CASE WHEN ?10 != 0 THEN ?12 ELSE NULL END,
                    CASE WHEN ?11 != 0 THEN ?12 ELSE NULL END,
                    1, ?12, ?12
                 )
                 ON CONFLICT(subject) DO UPDATE SET
                    email = COALESCE(excluded.email, google_provider_credentials.email),
                    client_id = excluded.client_id,
                    granted_scopes_json = excluded.granted_scopes_json,
                    access_token = excluded.access_token,
                    refresh_token = excluded.refresh_token,
                    token_received_at = excluded.token_received_at,
                    access_token_expires_at = excluded.access_token_expires_at,
                    issuer = COALESCE(excluded.issuer, google_provider_credentials.issuer),
                    last_refresh_at = CASE WHEN ?10 != 0 THEN ?12
                        ELSE google_provider_credentials.last_refresh_at END,
                    last_scope_upgrade_at = CASE WHEN ?11 != 0 THEN ?12
                        ELSE google_provider_credentials.last_scope_upgrade_at END,
                    generation = google_provider_credentials.generation + 1,
                    updated_at = ?12",
                params![
                    subject,
                    email,
                    client_id,
                    granted_scopes_json,
                    encrypted_access_token,
                    encrypted_refresh_token,
                    token_received_at,
                    access_token_expires_at,
                    issuer,
                    refreshed,
                    scope_upgraded,
                    now,
                ],
            )
            .map_err(sqlite_error)?;
            Ok(())
        })
        .await
    }

    pub async fn upsert_verified_inbound_identity(
        &self,
        issuer: &str,
        subject: &str,
        email: &str,
        verified_at: i64,
    ) -> Result<(), AuthError> {
        let issuer = issuer.to_string();
        let subject = subject.to_string();
        let email = crate::util::normalize_email(email);
        self.with_conn(move |conn| {
            conn.execute(
                "INSERT INTO inbound_verified_identities
                   (identity_issuer, subject, email, provider_generation, verified_at)
                 SELECT ?1, ?2, ?3, generation, ?4 FROM inbound_identity_provider WHERE singleton = 1
                 ON CONFLICT(identity_issuer, subject, provider_generation) DO UPDATE SET
                   email = excluded.email, verified_at = excluded.verified_at",
                params![issuer, subject, email, verified_at],
            )
            .map_err(sqlite_error)?;
            Ok(())
        })
        .await
    }

    /// Atomic take-once via `DELETE ... RETURNING`.
    pub async fn take_upstream_oauth_state(
        &self,
        upstream_name: &str,
        subject: &str,
        csrf_token: &str,
        now: i64,
    ) -> Result<Option<UpstreamOauthStateRow>, AuthError> {
        let upstream_name = upstream_name.to_string();
        let subject = subject.to_string();
        let csrf_token = csrf_token.to_string();
        self.with_conn(move |conn| {
            conn.query_row(
                "DELETE FROM upstream_oauth_state
                 WHERE upstream_name = ?1
                   AND subject = ?2
                   AND csrf_token = ?3
                   AND expires_at > ?4
                 RETURNING upstream_name, subject, csrf_token, pkce_verifier, expected_issuer,
                           require_issuer, requested_scopes_json, created_at, expires_at,
                           token_endpoint, redirect_uri",
                params![upstream_name, subject, csrf_token, now],
                row_to_upstream_oauth_state,
            )
            .optional()
            .map_err(sqlite_error)
        })
        .await
    }

    pub async fn delete_dynamic_client_registration(
        &self,
        upstream_name: &str,
        subject: &str,
    ) -> Result<(), AuthError> {
        let upstream_name = upstream_name.to_string();
        let subject = subject.to_string();
        self.with_conn(move |conn| {
            conn.execute(
                "DELETE FROM upstream_oauth_dynamic_clients
                 WHERE upstream_name = ?1 AND subject = ?2",
                params![upstream_name, subject],
            )
            .map_err(sqlite_error)?;
            Ok(())
        })
        .await
    }

    pub async fn find_upstream_oauth_state_subject(
        &self,
        upstream_name: &str,
        csrf_token: &str,
        now: i64,
    ) -> Result<Option<String>, AuthError> {
        let upstream_name = upstream_name.to_string();
        let csrf_token = csrf_token.to_string();
        self.with_conn(move |conn| {
            conn.query_row(
                "SELECT subject
                 FROM upstream_oauth_state
                 WHERE upstream_name = ?1
                   AND csrf_token = ?2
                   AND expires_at > ?3",
                params![upstream_name, csrf_token, now],
                |row| row.get(0),
            )
            .optional()
            .map_err(sqlite_error)
        })
        .await
    }

    /// Insert a new refresh token row, storing a SHA-256 hash of the raw token
    /// as the primary key. The plaintext token is never persisted.
    ///
    /// Use [`Self::rotate_refresh_token`] when replacing an existing token so
    /// the swap remains atomic.
    pub async fn upsert_refresh_token(&self, token: RefreshTokenRow) -> Result<(), AuthError> {
        let hash = hash_token(&token.refresh_token);
        let encrypted_provider_rt = token
            .provider_refresh_token
            .as_deref()
            .map(|raw| maybe_encrypt(self.enc_key.as_deref(), raw))
            .transpose()?;
        self.with_conn(move |conn| {
            conn.execute(
                "INSERT INTO refresh_tokens (
                    refresh_token_hash, client_id, subject, resource, scope,
                    provider_refresh_token, created_at, expires_at,
                    identity_issuer, provider_generation, grant_family
                 ) SELECT ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, issuer, generation, lower(hex(randomblob(16)))
                     FROM inbound_identity_provider WHERE singleton = 1
                 ON CONFLICT(refresh_token_hash) DO UPDATE SET
                    client_id = excluded.client_id,
                    subject = excluded.subject,
                    resource = excluded.resource,
                    scope = excluded.scope,
                    provider_refresh_token = excluded.provider_refresh_token,
                    created_at = excluded.created_at,
                    expires_at = excluded.expires_at,
                    identity_issuer = excluded.identity_issuer,
                    provider_generation = excluded.provider_generation",
                params![
                    hash,
                    token.client_id,
                    token.subject,
                    token.resource,
                    token.scope,
                    encrypted_provider_rt,
                    token.created_at,
                    token.expires_at,
                ],
            )
            .map_err(sqlite_error)?;
            Ok(())
        })
        .await
    }

    /// Atomically replace an existing, unexpired refresh token with a new one.
    /// A missing or expired old token rolls back without inserting the new row.
    pub async fn rotate_refresh_token(
        &self,
        old_token: &str,
        new_token: RefreshTokenRow,
    ) -> Result<Option<RefreshTokenRow>, AuthError> {
        let old_hash = hash_token(old_token);
        let new_hash = hash_token(&new_token.refresh_token);
        let now = now_unix();
        let encrypted_provider_rt = new_token
            .provider_refresh_token
            .as_deref()
            .map(|raw| maybe_encrypt(self.enc_key.as_deref(), raw))
            .transpose()?;
        self.with_conn(move |conn| {
            let transaction = conn.transaction().map_err(sqlite_error)?;
            let rotated: Option<(Option<String>, Option<String>)> = transaction
                .query_row(
                    "DELETE FROM refresh_tokens
                     WHERE refresh_token_hash = ?1
                       AND expires_at > ?2
                     RETURNING grant_family, dpop_jkt",
                    params![old_hash, now],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .optional()
                .map_err(sqlite_error)?;

            let Some((family, dpop_jkt)) = rotated else {
                return Ok(None);
            };

            transaction
                .execute(
                    "INSERT INTO refresh_tokens (
                        refresh_token_hash, client_id, subject, resource, scope,
                        provider_refresh_token, created_at, expires_at, grant_family,
                        dpop_jkt
                     ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, coalesce(?9, lower(hex(randomblob(16)))), ?10)",
                    params![
                        new_hash,
                        new_token.client_id,
                        new_token.subject,
                        new_token.resource,
                        new_token.scope,
                        encrypted_provider_rt,
                        new_token.created_at,
                        new_token.expires_at,
                        family,
                        dpop_jkt,
                    ],
                )
                .map_err(sqlite_error)?;
            transaction.commit().map_err(sqlite_error)?;
            Ok(Some(new_token))
        })
        .await
    }

    /// Store the single reusable Google refresh credential for a verified subject.
    ///
    /// Local OAuth clients receive their own Labby refresh tokens, but they all
    /// reference this subject-scoped provider credential instead of copying the
    /// Google token into every client session.
    pub async fn upsert_google_provider_credential(
        &self,
        subject: &str,
        email: Option<&str>,
        refresh_token: &str,
    ) -> Result<(), AuthError> {
        let subject = subject.to_string();
        let email = email
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_ascii_lowercase);
        let encrypted_refresh_token = require_encrypt(self.enc_key.as_deref(), refresh_token)?;
        let now = now_unix();
        self.with_conn(move |conn| {
            conn.execute(
                "INSERT INTO google_provider_credentials (
                    subject, email, refresh_token, generation, created_at, updated_at
                 ) VALUES (?1, ?2, ?3, 1, ?4, ?4)
                 ON CONFLICT(subject) DO UPDATE SET
                    email = COALESCE(excluded.email, google_provider_credentials.email),
                    refresh_token = excluded.refresh_token,
                    generation = google_provider_credentials.generation + 1,
                    updated_at = excluded.updated_at",
                params![subject, email, encrypted_refresh_token, now],
            )
            .map_err(sqlite_error)?;
            Ok(())
        })
        .await
    }

    /// Whether the only allowed Google account already has a reusable credential.
    ///
    /// This email-scoped check is safe across arbitrary DCR client IDs because
    /// Google's refresh-token issuance is keyed by Google account and the Labby
    /// Google OAuth client, not by Labby's downstream OAuth client IDs.
    pub async fn has_google_provider_credential_for_email(
        &self,
        email: &str,
    ) -> Result<bool, AuthError> {
        let email = crate::util::normalize_email(email);
        self.with_conn(move |conn| {
            conn.query_row(
                "SELECT EXISTS(
                    SELECT 1 FROM google_provider_credentials
                    WHERE email = ?1 COLLATE NOCASE
                 )",
                params![email],
                |row| row.get::<_, i64>(0),
            )
            .map(|exists| exists != 0)
            .map_err(sqlite_error)
        })
        .await
    }

    /// Whether this local OAuth client holds an unexpired Lab refresh token.
    ///
    /// The check is scoped to `client_id`: consent established for one DCR
    /// client must not suppress the forced-consent flow for another client.
    pub async fn has_refresh_token_for_client(&self, client_id: &str) -> Result<bool, AuthError> {
        let now = now_unix();
        let client_id = client_id.to_string();
        self.with_conn(move |conn| {
            conn.query_row(
                "SELECT EXISTS(
                    SELECT 1 FROM refresh_tokens
                    WHERE expires_at > ?1 AND client_id = ?2
                 )",
                params![now, client_id],
                |row| row.get::<_, i64>(0),
            )
            .map(|exists| exists != 0)
            .map_err(sqlite_error)
        })
        .await
    }
}

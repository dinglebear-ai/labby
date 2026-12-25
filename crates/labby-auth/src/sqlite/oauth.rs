use rusqlite::{OptionalExtension, params};

use super::rows::*;
use super::{SqliteStore, UPSTREAM_OAUTH_STATE_MAX_TTL_SECS, sqlite_error};
use crate::error::AuthError;
use crate::types::{UpstreamOauthCredentialRow, UpstreamOauthStateRow};
use crate::util::now_unix;

impl SqliteStore {
    /// Replace only the exact encrypted credential loaded by a refresh.
    /// Encryption uses a fresh nonce on every write, including reauthorization,
    /// so deletion or replacement cannot be undone by a delayed response.
    pub async fn replace_upstream_oauth_credentials_if_current(
        &self,
        row: UpstreamOauthCredentialRow,
        expected_blob: Vec<u8>,
    ) -> Result<bool, AuthError> {
        self.with_conn(move |conn| {
            conn.execute(
                "UPDATE upstream_oauth_credentials SET client_id=?3,
                    granted_scopes_json=?4, token_blob=?5, token_blob_nonce=?6,
                    token_received_at=?7, access_token_expires_at=?8, refresh_token_present=?9
                 WHERE upstream_name=?1 AND subject=?2 AND token_blob=?10",
                params![
                    row.upstream_name,
                    row.subject,
                    row.client_id,
                    row.granted_scopes_json,
                    row.token_blob,
                    row.token_blob_nonce,
                    row.token_received_at,
                    row.access_token_expires_at,
                    i64::from(row.refresh_token_present),
                    expected_blob
                ],
            )
            .map(|changed| changed == 1)
            .map_err(sqlite_error)
        })
        .await
    }

    /// Remove only the exact encrypted credential used by a rejected refresh.
    /// A newer authorization has different ciphertext and remains unchanged.
    pub async fn delete_upstream_oauth_credentials_if_current(
        &self,
        upstream_name: &str,
        subject: &str,
        expected_blob: Vec<u8>,
    ) -> Result<bool, AuthError> {
        let upstream_name = upstream_name.to_string();
        let subject = subject.to_string();
        self.with_conn(move |conn| {
            conn.execute(
                "DELETE FROM upstream_oauth_credentials
                 WHERE upstream_name = ?1 AND subject = ?2 AND token_blob = ?3",
                params![upstream_name, subject, expected_blob],
            )
            .map(|changed| changed == 1)
            .map_err(sqlite_error)
        })
        .await
    }

    /// Insert an unattended grant only while its identity remains unclaimed.
    pub async fn insert_upstream_oauth_credentials_if_absent(
        &self,
        row: UpstreamOauthCredentialRow,
    ) -> Result<bool, AuthError> {
        self.with_conn(move |conn| {
            conn.execute("INSERT INTO upstream_oauth_credentials (
                upstream_name, subject, client_id, granted_scopes_json, token_blob, token_blob_nonce,
                token_received_at, access_token_expires_at, refresh_token_present
            ) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9) ON CONFLICT(upstream_name,subject) DO NOTHING",
            params![row.upstream_name,row.subject,row.client_id,row.granted_scopes_json,row.token_blob,row.token_blob_nonce,row.token_received_at,row.access_token_expires_at,i64::from(row.refresh_token_present)])
                .map(|changed| changed==1).map_err(sqlite_error)
        }).await
    }

    pub async fn upsert_upstream_oauth_credentials(
        &self,
        row: UpstreamOauthCredentialRow,
    ) -> Result<(), AuthError> {
        self.with_conn(move |conn| {
            conn.execute(
                "INSERT INTO upstream_oauth_credentials (
                    upstream_name, subject, client_id, granted_scopes_json,
                    token_blob, token_blob_nonce, token_received_at,
                    access_token_expires_at, refresh_token_present
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
                 ON CONFLICT(upstream_name, subject) DO UPDATE SET
                    client_id = excluded.client_id,
                    granted_scopes_json = excluded.granted_scopes_json,
                    token_blob = excluded.token_blob,
                    token_blob_nonce = excluded.token_blob_nonce,
                    token_received_at = excluded.token_received_at,
                    access_token_expires_at = excluded.access_token_expires_at,
                    refresh_token_present = excluded.refresh_token_present",
                params![
                    row.upstream_name,
                    row.subject,
                    row.client_id,
                    row.granted_scopes_json,
                    row.token_blob,
                    row.token_blob_nonce,
                    row.token_received_at,
                    row.access_token_expires_at,
                    i64::from(row.refresh_token_present),
                ],
            )
            .map_err(sqlite_error)?;
            Ok(())
        })
        .await
    }

    pub async fn find_upstream_oauth_credentials(
        &self,
        upstream_name: &str,
        subject: &str,
    ) -> Result<Option<UpstreamOauthCredentialRow>, AuthError> {
        let upstream_name = upstream_name.to_string();
        let subject = subject.to_string();
        self.with_conn(move |conn| {
            conn.query_row(
                "SELECT upstream_name, subject, client_id, granted_scopes_json,
                        token_blob, token_blob_nonce, token_received_at,
                        access_token_expires_at, refresh_token_present
                 FROM upstream_oauth_credentials
                 WHERE upstream_name = ?1 AND subject = ?2",
                params![upstream_name, subject],
                row_to_upstream_oauth_credentials,
            )
            .optional()
            .map_err(sqlite_error)
        })
        .await
    }

    pub async fn delete_upstream_oauth_credentials(
        &self,
        upstream_name: &str,
        subject: &str,
    ) -> Result<(), AuthError> {
        let upstream_name = upstream_name.to_string();
        let subject = subject.to_string();
        self.with_conn(move |conn| {
            conn.execute(
                "DELETE FROM upstream_oauth_credentials
                 WHERE upstream_name = ?1 AND subject = ?2",
                params![upstream_name, subject],
            )
            .map_err(sqlite_error)?;
            Ok(())
        })
        .await
    }

    /// Atomically remove credentials, dynamic registration and pending states
    /// for one upstream/subject identity. Any failed delete rolls back all work.
    pub async fn clear_upstream_oauth_identity(
        &self,
        upstream_name: &str,
        subject: &str,
    ) -> Result<(), AuthError> {
        let upstream_name = upstream_name.to_string();
        let subject = subject.to_string();
        self.with_conn(move |conn| {
            let transaction = conn.transaction().map_err(sqlite_error)?;
            transaction
                .execute(
                    "DELETE FROM upstream_oauth_credentials
                     WHERE upstream_name = ?1 AND subject = ?2",
                    params![upstream_name, subject],
                )
                .map_err(sqlite_error)?;
            transaction
                .execute(
                    "DELETE FROM upstream_oauth_dynamic_clients
                     WHERE upstream_name = ?1 AND subject = ?2",
                    params![upstream_name, subject],
                )
                .map_err(sqlite_error)?;
            transaction
                .execute(
                    "DELETE FROM upstream_oauth_state
                     WHERE upstream_name = ?1 AND subject = ?2",
                    params![upstream_name, subject],
                )
                .map_err(sqlite_error)?;
            transaction.commit().map_err(sqlite_error)
        })
        .await
    }

    /// The same for every subject of one upstream that starts with PREFIX.
    /// Returns how many rows went.
    pub async fn clear_upstream_oauth_identities(
        &self,
        upstream_name: &str,
        prefix: &str,
    ) -> Result<usize, AuthError> {
        let upstream_name = upstream_name.to_string();
        let prefix = prefix.to_string();
        self.with_conn(move |conn| {
            let transaction = conn.transaction().map_err(sqlite_error)?;
            let mut deleted = 0;
            for table in [
                "upstream_oauth_credentials",
                "upstream_oauth_dynamic_clients",
                "upstream_oauth_state",
            ] {
                deleted += transaction
                    .execute(
                        &format!(
                            "DELETE FROM {table}
                             WHERE upstream_name = ?1 AND substr(subject, 1, length(?2)) = ?2"
                        ),
                        params![upstream_name, prefix],
                    )
                    .map_err(sqlite_error)?;
            }
            transaction.commit().map_err(sqlite_error)?;
            Ok(deleted)
        })
        .await
    }

    pub async fn save_upstream_oauth_state(
        &self,
        row: UpstreamOauthStateRow,
    ) -> Result<(), AuthError> {
        if row.expires_at <= row.created_at
            || row.expires_at - row.created_at > UPSTREAM_OAUTH_STATE_MAX_TTL_SECS
        {
            return Err(AuthError::InvalidGrant(
                "state TTL exceeds 600s".to_string(),
            ));
        }
        let requested_scopes_json = serde_json::to_string(&row.requested_scopes)
            .map_err(|error| AuthError::Storage(format!("serialize requested scopes: {error}")))?;
        self.with_conn(move |conn| {
            conn.execute(
                "INSERT INTO upstream_oauth_state (
                    upstream_name, subject, csrf_token, pkce_verifier, expected_issuer,
                    require_issuer, requested_scopes_json, created_at, expires_at
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
                params![
                    row.upstream_name,
                    row.subject,
                    row.csrf_token,
                    row.pkce_verifier,
                    row.expected_issuer,
                    i64::from(row.require_issuer),
                    requested_scopes_json,
                    row.created_at,
                    row.expires_at,
                ],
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

    /// Look up `(upstream_name, subject)` by `csrf_token` alone.
    ///
    /// Used by the OAuth callback handler to recover the upstream identity from
    /// the state parameter without requiring the caller to know it upfront.
    pub async fn find_upstream_oauth_state_owner(
        &self,
        csrf_token: &str,
        now: i64,
    ) -> Result<Option<(String, String)>, AuthError> {
        let csrf_token = csrf_token.to_string();
        self.with_conn(move |conn| {
            conn.query_row(
                "SELECT upstream_name, subject
                 FROM upstream_oauth_state
                 WHERE csrf_token = ?1
                   AND expires_at > ?2",
                params![csrf_token, now],
                |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
            )
            .optional()
            .map_err(sqlite_error)
        })
        .await
    }

    /// Attach a validated browser return URL to one pending personal OAuth
    /// state. Returns `false` when no unexpired state matches all three keys.
    pub async fn set_upstream_oauth_state_return_to(
        &self,
        upstream_name: &str,
        subject: &str,
        csrf_token: &str,
        return_to: &str,
        now: i64,
    ) -> Result<bool, AuthError> {
        let (upstream_name, subject, csrf_token, return_to) = (
            upstream_name.to_string(),
            subject.to_string(),
            csrf_token.to_string(),
            return_to.to_string(),
        );
        self.with_conn(move |conn| {
            conn.execute(
                "UPDATE upstream_oauth_state SET return_to = ?4
                 WHERE upstream_name = ?1 AND subject = ?2 AND csrf_token = ?3
                   AND expires_at > ?5",
                params![upstream_name, subject, csrf_token, return_to, now],
            )
            .map(|updated| updated == 1)
            .map_err(sqlite_error)
        })
        .await
    }

    /// Read the browser return URL stored with a pending OAuth state, if any.
    /// The callback reads it before the code exchange consumes the state.
    pub async fn find_upstream_oauth_state_return_to(
        &self,
        csrf_token: &str,
        now: i64,
    ) -> Result<Option<String>, AuthError> {
        let csrf_token = csrf_token.to_string();
        self.with_conn(move |conn| {
            conn.query_row(
                "SELECT return_to FROM upstream_oauth_state
                 WHERE csrf_token = ?1 AND expires_at > ?2",
                params![csrf_token, now],
                |row| row.get::<_, Option<String>>(0),
            )
            .optional()
            .map(Option::flatten)
            .map_err(sqlite_error)
        })
        .await
    }

    /// Delete a pending OAuth state token by CSRF token to foreclose replay attacks after exchange failure.
    pub async fn delete_upstream_oauth_state_by_csrf(
        &self,
        csrf_token: &str,
        now: i64,
    ) -> Result<(), AuthError> {
        let csrf_token = csrf_token.to_string();
        self.with_conn(move |conn| {
            conn.execute(
                "DELETE FROM upstream_oauth_state
                 WHERE csrf_token = ?1
                   AND expires_at > ?2",
                params![csrf_token, now],
            )
            .map_err(sqlite_error)?;
            Ok(())
        })
        .await
    }

    /// Delete a pending upstream OAuth state regardless of its expiry.
    pub async fn delete_upstream_oauth_state(&self, csrf_token: &str) -> Result<(), AuthError> {
        let csrf_token = csrf_token.to_string();
        self.with_conn(move |conn| {
            conn.execute(
                "DELETE FROM upstream_oauth_state WHERE csrf_token = ?1",
                params![csrf_token],
            )
            .map_err(sqlite_error)?;
            Ok(())
        })
        .await
    }

    /// Bind a dynamic OAuth `client_id` to a pending CSRF state row.
    ///
    /// Called by `begin_authorization` after generating the authorization URL
    /// so that `complete_authorization_callback` can later look up which
    /// `client_id` was used for this specific flow (lab-77y5.15).
    pub async fn set_upstream_oauth_state_client_id(
        &self,
        upstream_name: &str,
        csrf_token: &str,
        client_id: &str,
    ) -> Result<(), AuthError> {
        let upstream_name = upstream_name.to_string();
        let csrf_token = csrf_token.to_string();
        let client_id = client_id.to_string();
        self.with_conn(move |conn| {
            conn.execute(
                "UPDATE upstream_oauth_state
                 SET dynamic_client_id = ?1
                 WHERE upstream_name = ?2
                   AND csrf_token = ?3",
                params![client_id, upstream_name, csrf_token],
            )
            .map_err(sqlite_error)?;
            Ok(())
        })
        .await
    }

    /// Retrieve the `dynamic_client_id` bound to a pending CSRF state row.
    ///
    /// Returns `None` when no row matches or the row has expired. Used by
    /// `complete_authorization_callback` to recover the exact `client_id` that
    /// was used when the authorization URL was generated (lab-77y5.15).
    pub async fn get_upstream_oauth_state_client_id(
        &self,
        upstream_name: &str,
        csrf_token: &str,
        now: i64,
    ) -> Result<Option<String>, AuthError> {
        let upstream_name = upstream_name.to_string();
        let csrf_token = csrf_token.to_string();
        self.with_conn(move |conn| {
            conn.query_row(
                "SELECT dynamic_client_id
                 FROM upstream_oauth_state
                 WHERE upstream_name = ?1
                   AND csrf_token = ?2
                   AND expires_at > ?3",
                params![upstream_name, csrf_token, now],
                |row| row.get::<_, Option<String>>(0),
            )
            .optional()
            .map(|opt| opt.flatten())
            .map_err(sqlite_error)
        })
        .await
    }

    /// Read pending OAuth state without consuming it.
    ///
    /// rmcp validates RFC 9207 issuer after `StateStore::load` and only then
    /// calls `StateStore::delete`. Keeping this SELECT non-consuming prevents
    /// a forged or malformed callback from burning the legitimate PKCE flow.
    pub async fn load_upstream_oauth_state(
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
                "SELECT upstream_name, subject, csrf_token, pkce_verifier, expected_issuer,
                        require_issuer, requested_scopes_json, created_at, expires_at
                 FROM upstream_oauth_state
                 WHERE upstream_name = ?1
                   AND subject = ?2
                   AND csrf_token = ?3
                   AND expires_at > ?4",
                params![upstream_name, subject, csrf_token, now],
                row_to_upstream_oauth_state,
            )
            .optional()
            .map_err(sqlite_error)
        })
        .await
    }

    /// Consume pending OAuth state after callback issuer validation succeeds.
    pub async fn delete_upstream_oauth_state_for_owner(
        &self,
        upstream_name: &str,
        subject: &str,
        csrf_token: &str,
    ) -> Result<(), AuthError> {
        let upstream_name = upstream_name.to_string();
        let subject = subject.to_string();
        let csrf_token = csrf_token.to_string();
        self.with_conn(move |conn| {
            conn.execute(
                "DELETE FROM upstream_oauth_state
                 WHERE upstream_name = ?1
                   AND subject = ?2
                   AND csrf_token = ?3",
                params![upstream_name, subject, csrf_token],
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
                           require_issuer, requested_scopes_json, created_at, expires_at",
                params![upstream_name, subject, csrf_token, now],
                row_to_upstream_oauth_state,
            )
            .optional()
            .map_err(sqlite_error)
        })
        .await
    }

    pub async fn save_dynamic_client_registration(
        &self,
        upstream_name: &str,
        subject: &str,
        client_id: &str,
    ) -> Result<(), AuthError> {
        let upstream_name = upstream_name.to_string();
        let subject = subject.to_string();
        let client_id = client_id.to_string();
        let now = now_unix();
        self.with_conn(move |conn| {
            conn.execute(
                "INSERT INTO upstream_oauth_dynamic_clients (upstream_name, subject, client_id, created_at)
                 VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT(upstream_name, subject) DO UPDATE SET
                    client_id = excluded.client_id,
                    created_at = excluded.created_at",
                params![upstream_name, subject, client_id, now],
            )
            .map_err(sqlite_error)?;
            Ok(())
        })
        .await
    }

    pub async fn find_dynamic_client_registration(
        &self,
        upstream_name: &str,
        subject: &str,
    ) -> Result<Option<String>, AuthError> {
        let upstream_name = upstream_name.to_string();
        let subject = subject.to_string();
        self.with_conn(move |conn| {
            conn.query_row(
                "SELECT client_id
                 FROM upstream_oauth_dynamic_clients
                 WHERE upstream_name = ?1 AND subject = ?2",
                params![upstream_name, subject],
                |row| row.get(0),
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
}

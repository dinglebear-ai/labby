use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use rusqlite::types::Value;
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use sha2::{Digest, Sha256};
use tracing::warn;

mod allowlist;
mod assertions;
pub mod dpop;
#[cfg(test)]
#[path = "sqlite/tests.rs"]
mod extracted_tests;
mod google_credentials;
#[cfg(test)]
#[path = "sqlite/google_successor_tests.rs"]
mod google_successor_tests;
mod identity_provider;
mod migrations;
mod oauth;
mod rows;
#[cfg(any(test, feature = "test-helpers"))]
mod test_support;
mod tokens;
#[cfg(test)]
#[path = "sqlite/write_lock_tests.rs"]
mod write_lock_tests;
use migrations::run_migrations;
use rows::*;

use crate::at_rest::TokenEncryptionKey;
use crate::error::AuthError;
use crate::types::{
    AuthorizationCodeRow, AuthorizationRequestRow, BrowserLoginStateRow, BrowserSessionRow,
    NativeAuthorizationResultRow, RegisteredClient,
};

const UPSTREAM_OAUTH_STATE_MAX_TTL_SECS: i64 = 600;
const VERIFIED_IDENTITY_ORPHAN_GRACE_SECS: i64 = 600;
/// How many registrations are kept that nobody has signed in with. Anybody can
/// register a client, so without this the table would grow for ever.
const MAX_UNUSED_CLIENTS: i64 = 4_096;
/// Schema version for the `PRAGMA user_version` migration guard.
/// Increment this whenever a migration step is added to `run_migrations`.
use crate::util::{
    create_owner_only_file, discard_unfinished_owner_only_file, ensure_restrictive_permissions,
    now_unix, set_restrictive_permissions,
};

/// Newest auth database schema this build can open.
pub const SCHEMA_VERSION: i64 = migrations::SCHEMA_VERSION;
const SQLITE_BUSY_TIMEOUT_MS: u64 = 5_000;
const SQLITE_POOL_SIZE: usize = 4;
// Bound admitted operations, including active workers and async waiters.
// Saturation returns the existing storage error instead of growing a queue.
const SQLITE_PENDING_LIMIT: usize = 64;
static SQLITE_OPEN_LOCK: Mutex<()> = Mutex::new(());

/// One more pending sign-in: who asks for it and how many there may be of
/// everybody together.
pub struct PendingAdmission {
    requested_from: String,
    limit: usize,
}

impl PendingAdmission {
    /// An IPv6 caller is its /64, the least that a single subscriber has.
    #[must_use]
    pub fn new(from: std::net::IpAddr, limit: usize) -> Self {
        let requested_from = match from.to_canonical() {
            std::net::IpAddr::V4(address) => address.to_string(),
            std::net::IpAddr::V6(address) => {
                let network = std::net::Ipv6Addr::from_bits(address.to_bits() >> 64 << 64);
                format!("{network}/64")
            }
        };
        Self {
            requested_from,
            limit,
        }
    }

    /// Start the transaction that adds the sign-in, with room for it. At the
    /// limit the caller with the most pending sign-ins loses its oldest one,
    /// unless nobody has more than the one who asks: then the answer is no. So
    /// nobody can use up the limit for the others.
    fn begin<'a>(&self, conn: &'a mut Connection) -> Result<Transaction<'a>, AuthError> {
        const PENDING: &str = "WITH pending(source, state, requested_from, created_at) AS (
               SELECT 'authorization_requests', state, requested_from, created_at
                 FROM authorization_requests WHERE expires_at > ?1
               UNION ALL
               SELECT 'browser_login_states', state, requested_from, created_at
                 FROM browser_login_states WHERE expires_at > ?1)";
        let now = now_unix();
        let transaction = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(sqlite_error)?;
        let (pending, own): (i64, i64) = transaction
            .query_row(
                &format!(
                    "{PENDING} SELECT COUNT(*) + (SELECT COUNT(*) FROM native_authorization_results
                                                   WHERE expires_at > ?1),
                            COUNT(*) FILTER (WHERE requested_from = ?2)
                       FROM pending"
                ),
                params![now, self.requested_from],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .map_err(sqlite_error)?;
        if usize::try_from(pending).unwrap_or(usize::MAX) < self.limit {
            return Ok(transaction);
        }
        let largest: Option<(String, String, i64)> = transaction
            .query_row(
                &format!(
                    "{PENDING} SELECT source, state, held
                       FROM pending JOIN (SELECT requested_from, COUNT(*) AS held
                                            FROM pending GROUP BY requested_from)
                      USING (requested_from)
                      ORDER BY held DESC, created_at LIMIT 1"
                ),
                params![now],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .optional()
            .map_err(sqlite_error)?;
        let Some((source, state, _)) = largest.filter(|(_, _, held)| *held > own) else {
            return Err(AuthError::RateLimited {
                message: "too many pending authorization requests".to_string(),
                retry_after_ms: 5_000,
            });
        };
        transaction
            .execute(&format!("DELETE FROM {source} WHERE state = ?1"), [state])
            .map_err(sqlite_error)?;
        tracing::warn!(
            limit = self.limit,
            "pending sign-in limit reached; the caller with the most lost its oldest one"
        );
        Ok(transaction)
    }
}

#[derive(Clone)]
pub struct SqliteStore {
    conns: Arc<Vec<Arc<tokio::sync::Mutex<Connection>>>>,
    admission: Arc<tokio::sync::Semaphore>,
    next_conn: Arc<AtomicUsize>,
    path: Arc<PathBuf>,
    /// Optional at-rest encryption key for upstream provider refresh tokens.
    enc_key: Option<Arc<TokenEncryptionKey>>,
}

impl std::fmt::Debug for SqliteStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SqliteStore")
            .field("path", &self.path)
            .field("enc_key", &self.enc_key.as_ref().map(|_| "<redacted>"))
            .finish_non_exhaustive()
    }
}

impl SqliteStore {
    pub async fn open(path: PathBuf) -> Result<Self, AuthError> {
        Self::open_with_key(path, None).await
    }

    pub async fn open_with_key(
        path: PathBuf,
        enc_key: Option<TokenEncryptionKey>,
    ) -> Result<Self, AuthError> {
        let store = Self::open_as_found(path, enc_key).await?;
        store.cleanup_expired_bounded(256).await?;
        let encrypted_legacy_rows = store.encrypt_legacy_google_provider_credentials().await?;
        if encrypted_legacy_rows > 0 {
            warn!(
                encrypted_legacy_rows,
                "encrypted legacy plaintext Google provider credentials"
            );
        }
        Ok(store)
    }

    /// Open the database and leave what is in it alone: nothing expired is
    /// deleted. For commands that run while the gateway is stopped.
    pub async fn open_as_found(
        path: PathBuf,
        enc_key: Option<TokenEncryptionKey>,
    ) -> Result<Self, AuthError> {
        let path_for_open = path.clone();
        let conns = tokio::task::spawn_blocking(move || {
            open_connections(path_for_open.as_path(), SQLITE_POOL_SIZE)
        })
        .await;
        match conns {
            Ok(result) => result,
            Err(error) => Err(AuthError::Storage(format!(
                "sqlite open task failed: {error}"
            ))),
        }
        .map(|conns| Self {
            conns: Arc::new(
                conns
                    .into_iter()
                    .map(|conn| Arc::new(tokio::sync::Mutex::new(conn)))
                    .collect(),
            ),
            admission: Arc::new(tokio::sync::Semaphore::new(SQLITE_PENDING_LIMIT)),
            next_conn: Arc::new(AtomicUsize::new(0)),
            path: Arc::new(path),
            enc_key: enc_key.map(Arc::new),
        })
    }

    #[cfg(all(test, feature = "http-axum"))]
    pub(crate) async fn reopen_for_test(&self) -> Result<Self, AuthError> {
        Self::open_with_key(self.path.as_ref().clone(), self.enc_key.as_deref().cloned()).await
    }

    pub async fn pragma(&self, name: &str) -> Result<String, AuthError> {
        let pragma = match name {
            "journal_mode" | "busy_timeout" | "foreign_keys" => name.to_string(),
            other => {
                return Err(AuthError::Config(format!(
                    "unsupported pragma query `{other}`"
                )));
            }
        };

        self.with_conn(move |conn| {
            conn.query_row(&format!("PRAGMA {pragma};"), [], |row| {
                row.get::<_, Value>(0)
            })
            .map(|value| match value {
                Value::Text(text) => text,
                Value::Integer(int) => int.to_string(),
                other => format!("{other:?}"),
            })
            .map_err(sqlite_error)
        })
        .await
    }

    /// Store a client. Beyond `MAX_UNUSED_CLIENTS` the oldest ones that nobody
    /// signed in with make room, except those with a sign-in under way.
    pub async fn register_client(&self, client: RegisteredClient) -> Result<(), AuthError> {
        self.with_conn(move |conn| {
            let redirect_uris = serde_json::to_string(&client.redirect_uris)
                .map_err(|error| AuthError::Storage(format!("serialize redirect_uris: {error}")))?;
            let transaction = conn
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(sqlite_error)?;
            transaction
                .execute(
                    "INSERT INTO registered_clients
                    (client_id, redirect_uris, created_at, dpop_bound)
                 VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT(client_id) DO UPDATE SET
                    redirect_uris = excluded.redirect_uris,
                    created_at = excluded.created_at,
                    dpop_bound = excluded.dpop_bound",
                    params![
                        client.client_id,
                        redirect_uris,
                        client.created_at,
                        client.dpop_bound_access_tokens
                    ],
                )
                .map_err(sqlite_error)?;
            let unused: i64 = transaction
                .query_row(
                    "SELECT COUNT(*) FROM registered_clients WHERE used_at IS NULL",
                    [],
                    |row| row.get(0),
                )
                .map_err(sqlite_error)?;
            if unused > MAX_UNUSED_CLIENTS {
                let removed = transaction
                    .execute(
                        "DELETE FROM registered_clients WHERE client_id IN (
                            SELECT client_id FROM registered_clients
                             WHERE used_at IS NULL AND client_id <> ?1
                               AND client_id NOT IN (SELECT client_id FROM authorization_requests)
                               AND client_id NOT IN (SELECT client_id FROM authorization_codes)
                               AND client_id NOT IN (SELECT client_id FROM refresh_tokens)
                             ORDER BY created_at LIMIT ?2)",
                        params![client.client_id, unused - MAX_UNUSED_CLIENTS],
                    )
                    .map_err(sqlite_error)?;
                tracing::info!(
                    removed,
                    limit = MAX_UNUSED_CLIENTS,
                    "removed the oldest oauth client registrations that nobody signed in with"
                );
            }
            transaction.commit().map_err(sqlite_error)
        })
        .await
    }

    pub async fn find_client(
        &self,
        client_id: &str,
    ) -> Result<Option<RegisteredClient>, AuthError> {
        let client_id = client_id.to_string();
        self.with_conn(move |conn| {
            conn.query_row(
                "SELECT client_id, redirect_uris, created_at, dpop_bound
                 FROM registered_clients
                 WHERE client_id = ?1",
                params![client_id],
                |row| {
                    let redirect_uris: String = row.get(1)?;
                    let redirect_uris = serde_json::from_str(&redirect_uris).map_err(|error| {
                        rusqlite::Error::FromSqlConversionFailure(
                            1,
                            rusqlite::types::Type::Text,
                            Box::new(error),
                        )
                    })?;
                    Ok(RegisteredClient {
                        client_id: row.get(0)?,
                        redirect_uris,
                        created_at: row.get(2)?,
                        token_endpoint_auth_method: "none".to_string(),
                        token_endpoint_auth_methods: Vec::new(),
                        jwks: None,
                        jwks_uri: None,
                        dpop_bound_access_tokens: row.get(3)?,
                    })
                },
            )
            .optional()
            .map_err(sqlite_error)
        })
        .await
    }

    pub async fn insert_bound_authorization_request(
        &self,
        request: AuthorizationRequestRow,
        binding: crate::types::ProviderBinding,
        admission: PendingAdmission,
    ) -> Result<(), AuthError> {
        self.with_conn(move |conn| {
            let transaction = admission.begin(conn)?;
            let count = transaction
                .execute(
                    "INSERT INTO authorization_requests (
                    state, client_id, redirect_uri, client_state, resource, scope,
                    provider_code_verifier, code_challenge, code_challenge_method,
                    created_at, expires_at, native_poll_token_hash, identity_issuer,
                    provider_generation, requested_from)
                 SELECT ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15
                  WHERE EXISTS (SELECT 1 FROM inbound_identity_provider
                    WHERE singleton = 1 AND issuer = ?13 AND generation = ?14)",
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
                        binding.identity_issuer,
                        binding.provider_generation,
                        admission.requested_from
                    ],
                )
                .map_err(sqlite_error)?;
            if count == 1 {
                transaction.commit().map_err(sqlite_error)
            } else {
                Err(AuthError::InvalidGrant(
                    "inbound provider runtime is no longer active".into(),
                ))
            }
        })
        .await
    }

    pub async fn take_bound_authorization_request(
        &self,
        state: &str,
    ) -> Result<crate::types::ProviderBound<AuthorizationRequestRow>, AuthError> {
        let state = state.to_string();
        let now = now_unix();
        self.with_conn(move |conn| {
            conn.query_row(
                "DELETE FROM authorization_requests
                 WHERE state = ?1 AND expires_at > ?2
                   AND provider_generation = (SELECT generation FROM inbound_identity_provider WHERE singleton = 1)
                 RETURNING state, client_id, redirect_uri, client_state, scope, provider_code_verifier,
                           code_challenge, code_challenge_method, created_at, expires_at, resource,
                           native_poll_token_hash, identity_issuer, provider_generation",
                params![state, now],
                |row| Ok(crate::types::ProviderBound {
                    value: row_to_authorization_request(row)?,
                    binding: crate::types::ProviderBinding {
                        identity_issuer: row.get(12)?,
                        provider_generation: row.get(13)?,
                    },
                }),
            ).map_err(|error| match error {
                rusqlite::Error::QueryReturnedNoRows => AuthError::InvalidGrant(
                    "authorization state is missing, expired, or already used".into()),
                other => sqlite_error(other),
            })
        }).await
    }

    pub async fn insert_bound_auth_code(
        &self,
        code: AuthorizationCodeRow,
        binding: crate::types::ProviderBinding,
    ) -> Result<(), AuthError> {
        self.with_conn(move |conn| {
            // Somebody signed in with this client, so it stays registered.
            conn.execute(
                "UPDATE registered_clients SET used_at = ?2 WHERE client_id = ?1",
                params![code.client_id, code.created_at],
            )
            .map_err(sqlite_error)?;
            let count = conn
                .execute(
                    "INSERT INTO authorization_codes (
                    code, client_id, subject, redirect_uri, resource, scope,
                    code_challenge, code_challenge_method, provider_refresh_token,
                    created_at, expires_at, identity_issuer, provider_generation)
                 SELECT ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13
                  WHERE EXISTS (SELECT 1 FROM inbound_identity_provider
                    WHERE singleton = 1 AND issuer = ?12 AND generation = ?13)",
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
                        binding.identity_issuer,
                        binding.provider_generation
                    ],
                )
                .map_err(sqlite_error)?;
            if count == 1 {
                Ok(())
            } else {
                Err(AuthError::InvalidGrant(
                    "inbound provider changed while authorization was in progress".into(),
                ))
            }
        })
        .await
    }

    /// Test-only primitive for exercising one-time and expiry semantics without
    /// bypassing verified redemption in production code.
    #[cfg(test)]
    pub(crate) async fn redeem_auth_code(
        &self,
        code: &str,
    ) -> Result<AuthorizationCodeRow, AuthError> {
        let code = code.to_string();
        let now = now_unix();
        self.with_conn(move |conn| {
            conn.query_row(
                "DELETE FROM authorization_codes
                 WHERE code = ?1
                   AND expires_at > ?2
                   AND provider_generation = (SELECT generation FROM inbound_identity_provider WHERE singleton = 1)
                 RETURNING code, client_id, subject, redirect_uri, scope,
                           code_challenge, code_challenge_method, provider_refresh_token,
                           created_at, expires_at, resource",
                params![code, now],
                row_to_authorization_code,
            )
            .map_err(|error| match error {
                rusqlite::Error::QueryReturnedNoRows => AuthError::InvalidGrant(
                    "authorization code is missing, expired, or already redeemed".to_string(),
                ),
                other => sqlite_error(other),
            })
        })
        .await
    }

    pub async fn redeem_bound_verified_auth_code(
        &self,
        code: &str,
        client_id: &str,
        redirect_uri: &str,
        resource: Option<&str>,
        code_challenge: &str,
        code_challenge_method: &str,
    ) -> Result<crate::types::ProviderBound<AuthorizationCodeRow>, AuthError> {
        let (code, client_id, redirect_uri, resource, code_challenge, code_challenge_method) = (
            code.to_string(),
            client_id.to_string(),
            redirect_uri.to_string(),
            resource.map(str::to_string),
            code_challenge.to_string(),
            code_challenge_method.to_string(),
        );
        let now = now_unix();
        self.with_conn(move |conn| conn.query_row(
            "DELETE FROM authorization_codes
             WHERE code = ?1 AND expires_at > ?2
               AND provider_generation = (SELECT generation FROM inbound_identity_provider WHERE singleton = 1)
               AND client_id = ?3 AND redirect_uri = ?4 AND (?5 IS NULL OR resource = ?5)
               AND code_challenge = ?6 AND code_challenge_method = ?7
             RETURNING code, client_id, subject, redirect_uri, scope, code_challenge,
               code_challenge_method, provider_refresh_token, created_at, expires_at, resource,
               identity_issuer, provider_generation",
            params![code, now, client_id, redirect_uri, resource, code_challenge, code_challenge_method],
            |row| Ok(crate::types::ProviderBound {
                value: row_to_authorization_code(row)?,
                binding: crate::types::ProviderBinding {
                    identity_issuer: row.get(11)?, provider_generation: row.get(12)?,
                },
            }),
        ).map_err(|error| match error {
            rusqlite::Error::QueryReturnedNoRows => AuthError::InvalidGrant(
                "authorization code is missing, expired, already redeemed, or does not match the grant".into()),
            other => sqlite_error(other),
        })).await
    }

    pub async fn upsert_browser_session(
        &self,
        mut session: BrowserSessionRow,
    ) -> Result<(), AuthError> {
        if let Some(binding) = session.project_binding.as_ref() {
            if session.subject != binding.subject {
                return Err(AuthError::Validation(
                    "project session subject does not match its authorization binding".into(),
                ));
            }
            let cap = i64::try_from(binding.source_credential_expires_at).map_err(|_| {
                AuthError::Validation(
                    "project session expiry is outside the supported range".into(),
                )
            })?;
            session.expires_at = session.expires_at.min(cap);
        }
        let project_binding_json = session
            .project_binding
            .as_ref()
            .map(serde_json::to_string)
            .transpose()
            .map_err(|error| {
                AuthError::Storage(format!("project session encoding failed: {error}"))
            })?;
        self.with_conn(move |conn| {
            conn.execute(
                "INSERT INTO browser_sessions (
                    session_id, subject, email, csrf_token, created_at, expires_at, project_binding_json
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
                 ON CONFLICT(session_id) DO UPDATE SET
                    subject = excluded.subject,
                    email = excluded.email,
                    csrf_token = excluded.csrf_token,
                    created_at = excluded.created_at,
                    expires_at = excluded.expires_at,
                    project_binding_json = excluded.project_binding_json",
                params![
                    session.session_id,
                    session.subject,
                    session.email,
                    session.csrf_token,
                    session.created_at,
                    session.expires_at,
                    project_binding_json,
                ],
            )
            .map_err(sqlite_error)?;
            Ok(())
        })
        .await
    }

    pub async fn find_browser_session(
        &self,
        session_id: &str,
    ) -> Result<Option<BrowserSessionRow>, AuthError> {
        let session_id = session_id.to_string();
        let now = now_unix();
        self.with_conn(move |conn| {
            conn.query_row(
                "SELECT session_id, subject, email, csrf_token, created_at, expires_at, project_binding_json
                 FROM browser_sessions
                 WHERE session_id = ?1
                   AND expires_at > ?2
                   AND provider_generation = (SELECT generation FROM inbound_identity_provider WHERE singleton = 1)",
                params![session_id, now],
                row_to_browser_session,
            )
            .optional()
            .map_err(sqlite_error)
        })
        .await
    }

    pub async fn find_authorized_bound_browser_session(
        &self,
        session_id: &str,
        admin_emails: &[String],
        allowed_domains: &[String],
    ) -> Result<Option<(crate::types::ProviderBound<BrowserSessionRow>, bool)>, AuthError> {
        let session_id = session_id.to_string();
        let admin_emails = serde_json::to_string(admin_emails)
            .map_err(|error| AuthError::Storage(format!("encode admin emails: {error}")))?;
        let domains = serde_json::to_string(allowed_domains)
            .map_err(|error| AuthError::Storage(format!("encode allowed domains: {error}")))?;
        let now = now_unix();
        self.with_conn(move |conn| {
            conn.query_row(
                "SELECT session_id, subject, email, csrf_token, created_at, expires_at,
                        project_binding_json, identity_issuer, provider_generation,
                        CASE WHEN email IS NOT NULL AND (
                          EXISTS (SELECT 1 FROM json_each(?3) WHERE lower(value) = lower(browser_sessions.email)) OR
                          EXISTS (SELECT 1 FROM allowed_users WHERE allowed_users.email = browser_sessions.email COLLATE NOCASE) OR
                          EXISTS (SELECT 1 FROM json_each(?4) WHERE
                            lower(value) = lower(substr(browser_sessions.email, instr(browser_sessions.email, '@') + 1)))
                        ) THEN 1 ELSE 0 END
                   FROM browser_sessions
                  WHERE session_id = ?1 AND expires_at > ?2
                    AND provider_generation = (SELECT generation FROM inbound_identity_provider WHERE singleton = 1)",
                params![session_id, now, admin_emails, domains],
                |row| Ok((crate::types::ProviderBound {
                    value: row_to_browser_session(row)?,
                    binding: crate::types::ProviderBinding {
                        identity_issuer: row.get(7)?, provider_generation: row.get(8)?,
                    },
                }, row.get::<_, i64>(9)? != 0)),
            ).optional().map_err(sqlite_error)
        }).await
    }

    pub async fn find_bound_browser_session(
        &self,
        session_id: &str,
    ) -> Result<Option<crate::types::ProviderBound<BrowserSessionRow>>, AuthError> {
        let session_id = session_id.to_string();
        let now = now_unix();
        self.with_conn(move |conn| conn.query_row(
            "SELECT session_id, subject, email, csrf_token, created_at, expires_at,
                    project_binding_json, identity_issuer, provider_generation
             FROM browser_sessions WHERE session_id = ?1 AND expires_at > ?2
               AND provider_generation = (SELECT generation FROM inbound_identity_provider WHERE singleton = 1)",
            params![session_id, now],
            |row| Ok(crate::types::ProviderBound {
                value: row_to_browser_session(row)?,
                binding: crate::types::ProviderBinding {
                    identity_issuer: row.get(7)?, provider_generation: row.get(8)?,
                },
            }),
        ).optional().map_err(sqlite_error)).await
    }

    pub async fn upsert_bound_browser_session(
        &self,
        session: BrowserSessionRow,
        binding: crate::types::ProviderBinding,
    ) -> Result<(), AuthError> {
        let project_binding_json = session
            .project_binding
            .as_ref()
            .map(serde_json::to_string)
            .transpose()
            .map_err(|error| {
                AuthError::Storage(format!("project session encoding failed: {error}"))
            })?;
        self.with_conn(move |conn| {
            let count = conn.execute(
                "INSERT INTO browser_sessions (session_id, subject, email, csrf_token, created_at,
                    expires_at, project_binding_json, identity_issuer, provider_generation)
                 SELECT ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9
                  WHERE EXISTS (SELECT 1 FROM inbound_identity_provider
                    WHERE singleton = 1 AND issuer = ?8 AND generation = ?9)",
                params![session.session_id, session.subject, session.email, session.csrf_token,
                    session.created_at, session.expires_at, project_binding_json,
                    binding.identity_issuer, binding.provider_generation],
            ).map_err(sqlite_error)?;
            if count == 1 {
                Ok(())
            } else {
                Err(AuthError::InvalidGrant(
                    "inbound provider changed while browser login was in progress".into(),
                ))
            }
        })
        .await
    }

    pub async fn revoke_browser_session(&self, session_id: &str) -> Result<(), AuthError> {
        let session_id = session_id.to_string();
        self.with_conn(move |conn| {
            conn.execute(
                "DELETE FROM browser_sessions WHERE session_id = ?1",
                params![session_id],
            )
            .map_err(sqlite_error)?;
            Ok(())
        })
        .await
    }

    pub async fn insert_bound_browser_login_state(
        &self,
        login: BrowserLoginStateRow,
        binding: crate::types::ProviderBinding,
        admission: PendingAdmission,
    ) -> Result<(), AuthError> {
        self.with_conn(move |conn| {
            let transaction = admission.begin(conn)?;
            let count = transaction
                .execute(
                    "INSERT INTO browser_login_states (
                    state, return_to, provider_code_verifier, created_at, expires_at,
                    identity_issuer, provider_generation, requested_from)
                 SELECT ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8
                  WHERE EXISTS (SELECT 1 FROM inbound_identity_provider
                    WHERE singleton = 1 AND issuer = ?6 AND generation = ?7)",
                    params![
                        login.state,
                        login.return_to,
                        login.provider_code_verifier,
                        login.created_at,
                        login.expires_at,
                        binding.identity_issuer,
                        binding.provider_generation,
                        admission.requested_from
                    ],
                )
                .map_err(sqlite_error)?;
            if count == 1 {
                transaction.commit().map_err(sqlite_error)
            } else {
                Err(AuthError::InvalidGrant(
                    "inbound provider runtime is no longer active".into(),
                ))
            }
        })
        .await
    }

    pub async fn take_bound_browser_login_state(
        &self,
        state: &str,
    ) -> Result<Option<crate::types::ProviderBound<BrowserLoginStateRow>>, AuthError> {
        let state = state.to_string();
        let now = now_unix();
        self.with_conn(move |conn| conn.query_row(
            "DELETE FROM browser_login_states WHERE state = ?1 AND expires_at > ?2
               AND provider_generation = (SELECT generation FROM inbound_identity_provider WHERE singleton = 1)
             RETURNING state, return_to, provider_code_verifier, created_at, expires_at,
                       identity_issuer, provider_generation",
            params![state, now],
            |row| Ok(crate::types::ProviderBound {
                value: row_to_browser_login_state(row)?,
                binding: crate::types::ProviderBinding {
                    identity_issuer: row.get(5)?, provider_generation: row.get(6)?,
                },
            }),
        ).optional().map_err(sqlite_error)).await
    }

    pub async fn insert_bound_native_authorization_result(
        &self,
        result: NativeAuthorizationResultRow,
        binding: crate::types::ProviderBinding,
    ) -> Result<(), AuthError> {
        self.with_conn(move |conn| {
            let count = conn
                .execute(
                    "INSERT INTO native_authorization_results
                   (poll_token_hash, code, created_at, expires_at, provider_generation)
                 SELECT ?1, ?2, ?3, ?4, ?5
                  WHERE EXISTS (SELECT 1 FROM inbound_identity_provider
                    WHERE singleton = 1 AND issuer = ?6 AND generation = ?5)
                 ON CONFLICT(poll_token_hash) DO UPDATE SET code = excluded.code,
                   created_at = excluded.created_at, expires_at = excluded.expires_at,
                   provider_generation = excluded.provider_generation",
                    params![
                        result.poll_token_hash,
                        result.code,
                        result.created_at,
                        result.expires_at,
                        binding.provider_generation,
                        binding.identity_issuer
                    ],
                )
                .map_err(sqlite_error)?;
            if count == 1 {
                Ok(())
            } else {
                Err(AuthError::InvalidGrant(
                    "inbound provider changed while native authorization was in progress".into(),
                ))
            }
        })
        .await
    }

    /// One-shot read-and-delete of a pending native-flow authorization code.
    pub async fn take_native_authorization_result(
        &self,
        poll_token_hash: &str,
    ) -> Result<Option<NativeAuthorizationResultRow>, AuthError> {
        let poll_token_hash = poll_token_hash.to_string();
        let now = now_unix();
        self.with_conn(move |conn| {
            conn.query_row(
                "DELETE FROM native_authorization_results
                 WHERE poll_token_hash = ?1
                   AND expires_at > ?2
                   AND provider_generation = (SELECT generation FROM inbound_identity_provider WHERE singleton = 1)
                 RETURNING poll_token_hash, code, created_at, expires_at",
                params![poll_token_hash, now],
                row_to_native_authorization_result,
            )
            .optional()
            .map_err(sqlite_error)
        })
        .await
    }

    /// Delete expired rows from all short-lived tables. Also drops upstream OAuth
    /// credential rows whose access token has expired AND have no refresh token
    /// available for re-use (SEC-9). Returns the total number of deleted rows.
    pub async fn cleanup_expired(&self) -> Result<u64, AuthError> {
        self.cleanup_expired_bounded(u32::MAX).await
    }

    /// Delete at most `limit` expired rows from each short-lived table.
    ///
    /// The fixed table set gives the operation a hard upper bound while ensuring
    /// a busy table cannot starve cleanup of the tables that follow it.
    pub async fn cleanup_expired_bounded(&self, limit: u32) -> Result<u64, AuthError> {
        let now = now_unix();
        self.with_conn(move |conn| {
            let transaction = conn.transaction().map_err(sqlite_error)?;
            let mut total: u64 = 0;
            for (table, key) in [
                ("authorization_requests", "state"),
                ("authorization_codes", "code"),
                ("dpop_key_bindings", "id"),
                ("refresh_token_replays", "predecessor_token_hash"),
                ("refresh_tokens", "refresh_token_hash"),
                ("browser_sessions", "session_id"),
                ("browser_login_states", "state"),
                ("native_authorization_results", "poll_token_hash"),
                // Nothing writes these two since the desktop app was removed.
                // Rows left by an older release still expire here.
                ("desktop_login_states", "state_hash"),
                ("desktop_session_handoffs", "poll_token_hash"),
            ] {
                let deleted = transaction
                    .execute(
                        &format!(
                            "DELETE FROM {table} WHERE {key} IN (
                                SELECT {key} FROM {table} WHERE expires_at <= ?1 LIMIT ?2
                             )"
                        ),
                        params![now, i64::from(limit)],
                    )
                    .map_err(sqlite_error)?;
                total += deleted as u64;
            }
            let deleted = transaction
                .execute(
                    "DELETE FROM assertion_jtis WHERE (issuer, jti) IN (
                            SELECT issuer, jti FROM assertion_jtis
                            WHERE expires_at <= ?1 LIMIT ?2
                         )",
                    params![now, i64::from(limit)],
                )
                .map_err(sqlite_error)?;
            total += deleted as u64;
            let deleted = transaction
                .execute(
                    "DELETE FROM inbound_verified_identities
                     WHERE (identity_issuer, subject, provider_generation) IN (
                       SELECT identity_issuer, subject, provider_generation
                       FROM inbound_verified_identities AS identity
                       WHERE verified_at <= ?2 AND NOT EXISTS (
                         SELECT 1 FROM authorization_codes AS code
                         WHERE code.identity_issuer = identity.identity_issuer
                           AND code.subject = identity.subject
                           AND code.provider_generation = identity.provider_generation
                       ) AND NOT EXISTS (
                         SELECT 1 FROM refresh_tokens AS token
                         WHERE token.identity_issuer = identity.identity_issuer
                           AND token.subject = identity.subject
                           AND token.provider_generation = identity.provider_generation
                       ) AND NOT EXISTS (
                         SELECT 1 FROM browser_sessions AS session
                         WHERE session.identity_issuer = identity.identity_issuer
                           AND session.subject = identity.subject
                           AND session.provider_generation = identity.provider_generation
                       )
                       LIMIT ?1
                     )",
                    params![
                        i64::from(limit),
                        now.saturating_sub(VERIFIED_IDENTITY_ORPHAN_GRACE_SECS)
                    ],
                )
                .map_err(sqlite_error)?;
            total += deleted as u64;
            let deleted = transaction
                .execute(
                    "DELETE FROM upstream_oauth_state
                         WHERE (upstream_name, subject, csrf_token) IN (
                            SELECT upstream_name, subject, csrf_token FROM upstream_oauth_state
                            WHERE expires_at <= ?1 LIMIT ?2
                         )",
                    params![now, i64::from(limit)],
                )
                .map_err(sqlite_error)?;
            total += deleted as u64;
            let deleted = transaction
                .execute(
                    "DELETE FROM upstream_oauth_credentials
                         WHERE (upstream_name, subject) IN (
                            SELECT upstream_name, subject FROM upstream_oauth_credentials
                            WHERE access_token_expires_at <= ?1 AND refresh_token_present = 0
                            LIMIT ?2
                         )",
                    params![now, i64::from(limit)],
                )
                .map_err(sqlite_error)?;
            total += deleted as u64;
            transaction.commit().map_err(sqlite_error)?;
            Ok(total)
        })
        .await
    }

    async fn with_conn<T, F>(&self, op: F) -> Result<T, AuthError>
    where
        T: Send + 'static,
        F: FnOnce(&mut Connection) -> Result<T, AuthError> + Send + 'static,
    {
        let conns = Arc::clone(&self.conns);
        let path = Arc::clone(&self.path);
        let len = conns.len();
        let idx = self.next_conn.fetch_add(1, Ordering::Relaxed) % len;
        let permit = self
            .admission
            .clone()
            .try_acquire_owned()
            .map_err(|_| AuthError::Storage("sqlite store busy".to_string()))?;
        // Park connection waiters asynchronously. Retain both capacity and the
        // connection in the blocking worker even when its caller is cancelled.
        let mut guard = {
            // Prefer any idle connection before queueing on the round-robin
            // candidate. A busy connection must not strand idle pool capacity.
            let available = (0..len)
                .find_map(|offset| conns[(idx + offset) % len].clone().try_lock_owned().ok());
            match available {
                Some(guard) => guard,
                None => conns[idx].clone().lock_owned().await,
            }
        };
        tokio::task::spawn_blocking(move || {
            let _permit = permit;
            validate_or_reopen_connection(&mut guard, path.as_ref())?;
            op(&mut guard)
        })
        .await
        .map_err(|error| AuthError::Storage(format!("sqlite task failed: {error}")))?
    }

    #[cfg(test)]
    fn connection_count(&self) -> usize {
        self.conns.len()
    }
}

fn open_connections(path: &Path, count: usize) -> Result<Vec<Connection>, AuthError> {
    let _open_guard = SQLITE_OPEN_LOCK
        .lock()
        .map_err(|_| AuthError::Storage("sqlite open lock poisoned".to_string()))?;
    // SQLite ignores busy_timeout when switching into WAL mode, so concurrent
    // first opens hold this lock file until the connection is configured.
    // Relative store paths are allowed; the lock helper needs an absolute one.
    let mut lock_path = std::path::absolute(path)
        .map_err(|error| AuthError::Storage(format!("resolve auth database path: {error}")))?
        .into_os_string();
    lock_path.push(".lock");
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|error| {
            AuthError::Storage(format!("create auth database directory: {error}"))
        })?;
    }
    let init_lock = crate::util::open_restricted_lock_file(Path::new(&lock_path))?;
    init_lock
        .lock()
        .map_err(|error| AuthError::Storage(format!("lock auth database: {error}")))?;
    // Under the lock no other first open is between creating and filling it.
    discard_unfinished_owner_only_file(path)?;
    (0..count).map(|_| open_connection(path)).collect()
}

#[allow(clippy::too_many_lines)]
fn open_connection(path: &Path) -> Result<Connection, AuthError> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|error| {
            AuthError::Storage(format!(
                "create auth database directory `{}`: {error}",
                parent.display()
            ))
        })?;
    }

    if !path.exists() {
        // SQLite would create the file with the umask's mode. Its sidecars
        // copy the mode of the database.
        create_owner_only_file(path)?;
    }
    // Before SQLite writes anything, also to a file that appeared meanwhile.
    ensure_restrictive_permissions(path)?;

    let conn = Connection::open(path).map_err(sqlite_error)?;
    let current_schema: i64 = conn
        .query_row("PRAGMA user_version;", [], |row| row.get(0))
        .map_err(sqlite_error)?;
    if current_schema > migrations::SCHEMA_VERSION {
        return Err(AuthError::Storage(format!(
            "auth database schema version {current_schema} is newer than supported version {}",
            migrations::SCHEMA_VERSION
        )));
    }
    conn.busy_timeout(std::time::Duration::from_millis(SQLITE_BUSY_TIMEOUT_MS))
        .map_err(sqlite_error)?;
    conn.pragma_update(None, "journal_mode", "WAL")
        .map_err(sqlite_error)?;
    conn.pragma_update(None, "foreign_keys", "ON")
        .map_err(sqlite_error)?;
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS registered_clients (
            client_id TEXT PRIMARY KEY,
            redirect_uris TEXT NOT NULL,
            created_at INTEGER NOT NULL
        );
        CREATE TABLE IF NOT EXISTS authorization_requests (
            state TEXT PRIMARY KEY,
            client_id TEXT NOT NULL,
            redirect_uri TEXT NOT NULL,
            client_state TEXT NOT NULL,
            native_poll_token_hash TEXT,
            resource TEXT NOT NULL DEFAULT '',
            scope TEXT NOT NULL,
            provider_code_verifier TEXT NOT NULL,
            code_challenge TEXT NOT NULL,
            code_challenge_method TEXT NOT NULL,
            created_at INTEGER NOT NULL,
            expires_at INTEGER NOT NULL
        );
        CREATE TABLE IF NOT EXISTS authorization_codes (
            code TEXT PRIMARY KEY,
            client_id TEXT NOT NULL,
            subject TEXT NOT NULL,
            redirect_uri TEXT NOT NULL,
            resource TEXT NOT NULL DEFAULT '',
            scope TEXT NOT NULL,
            code_challenge TEXT NOT NULL,
            code_challenge_method TEXT NOT NULL,
            provider_refresh_token TEXT,
            created_at INTEGER NOT NULL,
            expires_at INTEGER NOT NULL
        );
        CREATE TABLE IF NOT EXISTS refresh_tokens (
            refresh_token_hash TEXT PRIMARY KEY,
            client_id TEXT NOT NULL REFERENCES registered_clients(client_id),
            subject TEXT NOT NULL,
            resource TEXT NOT NULL DEFAULT '',
            scope TEXT NOT NULL,
            provider_refresh_token TEXT,
            created_at INTEGER NOT NULL,
            expires_at INTEGER NOT NULL
        );
        CREATE TABLE IF NOT EXISTS refresh_token_replays (
            predecessor_token_hash TEXT PRIMARY KEY,
            client_id TEXT NOT NULL,
            resource TEXT NOT NULL,
            response TEXT NOT NULL,
            replacement_token_hash TEXT NOT NULL
                REFERENCES refresh_tokens(refresh_token_hash) ON DELETE CASCADE,
            created_at INTEGER NOT NULL,
            expires_at INTEGER NOT NULL
        );
        CREATE INDEX IF NOT EXISTS idx_refresh_token_replays_expiry
            ON refresh_token_replays(expires_at);
        CREATE TABLE IF NOT EXISTS google_provider_credentials (
            subject TEXT PRIMARY KEY,
            email TEXT,
            client_id TEXT NOT NULL DEFAULT '',
            granted_scopes_json TEXT NOT NULL DEFAULT '[\"email\",\"openid\",\"profile\"]',
            access_token TEXT,
            refresh_token TEXT NOT NULL,
            token_received_at INTEGER,
            access_token_expires_at INTEGER,
            issuer TEXT,
            last_refresh_at INTEGER,
            last_scope_upgrade_at INTEGER,
            generation INTEGER NOT NULL,
            created_at INTEGER NOT NULL,
            updated_at INTEGER NOT NULL
        );
        CREATE INDEX IF NOT EXISTS idx_google_provider_credentials_email
            ON google_provider_credentials(email COLLATE NOCASE);
        CREATE TABLE IF NOT EXISTS google_provider_revocations (
            subject TEXT PRIMARY KEY,
            epoch INTEGER NOT NULL,
            updated_at INTEGER NOT NULL
        );
        CREATE TABLE IF NOT EXISTS assertion_jtis (
            issuer TEXT NOT NULL,
            jti TEXT NOT NULL,
            expires_at INTEGER NOT NULL,
            PRIMARY KEY (issuer, jti)
        );
        CREATE INDEX IF NOT EXISTS idx_assertion_jtis_expiry
            ON assertion_jtis(expires_at);
        CREATE TABLE IF NOT EXISTS browser_sessions (
            session_id TEXT PRIMARY KEY,
            subject TEXT NOT NULL,
            email TEXT,
            csrf_token TEXT NOT NULL,
            created_at INTEGER NOT NULL,
            expires_at INTEGER NOT NULL,
            project_binding_json TEXT
        );
        CREATE TABLE IF NOT EXISTS browser_login_states (
            state TEXT PRIMARY KEY,
            return_to TEXT NOT NULL,
            provider_code_verifier TEXT NOT NULL,
            created_at INTEGER NOT NULL,
            expires_at INTEGER NOT NULL
        );
        CREATE TABLE IF NOT EXISTS native_authorization_results (
            poll_token_hash TEXT PRIMARY KEY,
            code TEXT NOT NULL,
            created_at INTEGER NOT NULL,
            expires_at INTEGER NOT NULL
        );
        CREATE TABLE IF NOT EXISTS upstream_oauth_credentials (
            upstream_name             TEXT NOT NULL,
            subject                   TEXT NOT NULL,
            client_id                 TEXT NOT NULL,
            granted_scopes_json       TEXT NOT NULL,
            token_blob                BLOB NOT NULL,
            token_blob_nonce          BLOB NOT NULL,
            token_received_at         INTEGER NOT NULL,
            access_token_expires_at   INTEGER NOT NULL,
            refresh_token_present     INTEGER NOT NULL,
            PRIMARY KEY (upstream_name, subject)
        ) WITHOUT ROWID;
        CREATE TABLE IF NOT EXISTS upstream_oauth_state (
            upstream_name   TEXT NOT NULL,
            subject         TEXT NOT NULL,
            csrf_token      TEXT NOT NULL,
            pkce_verifier   TEXT NOT NULL,
            expected_issuer TEXT,
            require_issuer INTEGER NOT NULL DEFAULT 0,
            requested_scopes_json TEXT NOT NULL DEFAULT '[]',
            token_endpoint  TEXT,
            redirect_uri    TEXT,
            return_to       TEXT,
            created_at      INTEGER NOT NULL,
            expires_at      INTEGER NOT NULL,
            PRIMARY KEY (upstream_name, subject, csrf_token)
        ) WITHOUT ROWID;
        CREATE TABLE IF NOT EXISTS upstream_oauth_dynamic_clients (
            upstream_name   TEXT NOT NULL,
            subject         TEXT NOT NULL,
            client_id       TEXT NOT NULL,
            created_at      INTEGER NOT NULL,
            PRIMARY KEY (upstream_name, subject)
        ) WITHOUT ROWID;
        CREATE TABLE IF NOT EXISTS allowed_users (
            email       TEXT PRIMARY KEY NOT NULL,
            added_by    TEXT NOT NULL,
            created_at  INTEGER NOT NULL,
            role        TEXT NOT NULL DEFAULT 'member' CHECK(role IN ('member', 'admin'))
        );",
    )
    .map_err(sqlite_error)?;
    add_column_if_missing(
        &conn,
        "authorization_requests",
        "resource",
        "TEXT NOT NULL DEFAULT ''",
    )?;
    add_column_if_missing(
        &conn,
        "authorization_codes",
        "resource",
        "TEXT NOT NULL DEFAULT ''",
    )?;
    add_column_if_missing(
        &conn,
        "refresh_tokens",
        "resource",
        "TEXT NOT NULL DEFAULT ''",
    )?;
    add_column_if_missing(
        &conn,
        "allowed_users",
        "role",
        "TEXT NOT NULL DEFAULT 'member'",
    )?;

    ensure_restrictive_permissions(path)?;
    for suffix in ["-wal", "-shm"] {
        let sidecar = PathBuf::from(format!("{}{suffix}", path.display()));
        if sidecar.exists() {
            set_restrictive_permissions(&sidecar)?;
            ensure_restrictive_permissions(&sidecar)?;
        }
    }

    run_migrations(&conn)?;

    Ok(conn)
}

/// Compute a hex-encoded SHA-256 digest of a token for safe storage.
///
/// The raw token (24+ bytes of random entropy) has sufficient pre-image
/// resistance for SHA-256 to be appropriate here — Argon2 would add
/// per-request latency without a meaningful security benefit.
fn hash_token(token: &str) -> String {
    let digest = Sha256::digest(token.as_bytes());
    let mut hex = String::with_capacity(64);
    for byte in &digest {
        let _ = write!(&mut hex, "{byte:02x}");
    }
    hex
}

fn validate_or_reopen_connection(conn: &mut Connection, path: &Path) -> Result<(), AuthError> {
    let Err(error) = conn.query_row("SELECT 1", [], |row| row.get::<_, i64>(0)) else {
        return Ok(());
    };
    warn!(
        path = %path.display(),
        error = %error,
        "stale sqlite connection detected, reopening"
    );

    *conn = open_connection(path)?;
    conn.query_row("SELECT 1", [], |row| row.get::<_, i64>(0))
        .map(|_| ())
        .map_err(sqlite_error)
}

/// Begin a transaction that holds the write lock from the start.
///
/// Use it for any transaction that reads before it writes, and for schema steps:
/// `CREATE ... IF NOT EXISTS` only reads when the object exists. A deferred one takes
/// its snapshot at the read, and SQLite then refuses the first write at once,
/// without `busy_timeout`, if another connection holds the write lock or has
/// committed since. Taking the lock up front waits for its turn instead.
///
/// The connections here never nest transactions, so a shared reference is enough.
fn write_transaction(conn: &Connection) -> Result<Transaction<'_>, AuthError> {
    Transaction::new_unchecked(conn, TransactionBehavior::Immediate).map_err(sqlite_error)
}

impl From<rusqlite::Error> for AuthError {
    fn from(error: rusqlite::Error) -> Self {
        sqlite_error(error)
    }
}

#[allow(clippy::needless_pass_by_value)]
fn sqlite_error(error: rusqlite::Error) -> AuthError {
    AuthError::Storage(format!("sqlite error: {error}"))
}

fn add_column_if_missing(
    conn: &Connection,
    table: &str,
    column: &str,
    definition: &str,
) -> Result<(), AuthError> {
    let mut stmt = conn
        .prepare(&format!("PRAGMA table_info({table})"))
        .map_err(sqlite_error)?;
    let exists = stmt
        .query_map([], |row| row.get::<_, String>(1))
        .map_err(sqlite_error)?
        .collect::<rusqlite::Result<Vec<_>>>()
        .map_err(sqlite_error)?
        .iter()
        .any(|name| name == column);
    if !exists {
        conn.execute(
            &format!("ALTER TABLE {table} ADD COLUMN {column} {definition}"),
            [],
        )
        .map_err(sqlite_error)?;
    }
    Ok(())
}

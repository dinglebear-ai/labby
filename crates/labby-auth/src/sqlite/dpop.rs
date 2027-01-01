//! Which client key sign-ins, authorization codes and refresh tokens are tied
//! to (RFC 9449).

use rusqlite::{OptionalExtension as _, params};

use super::{SqliteStore, hash_token, sqlite_error};
use crate::error::AuthError;

/// A short-lived step of a sign-in.
#[derive(Clone, Copy)]
pub enum DpopBoundStep<'a> {
    /// A pending authorization request, by its state.
    Request(&'a str),
    /// An authorization code that was not redeemed yet.
    Code(&'a str),
    /// Labby's own pending sign-in to a connected server, by its state.
    Upstream(&'a str),
}

impl DpopBoundStep<'_> {
    fn id(self) -> String {
        match self {
            Self::Request(state) => format!("request:{}", hash_token(state)),
            Self::Code(code) => format!("code:{}", hash_token(code)),
            Self::Upstream(state) => format!("upstream:{}", hash_token(state)),
        }
    }
}

/// A binding outlives its step by this, so cleanup can never drop it first and
/// leave the step usable without the key.
const BINDING_GRACE_SECS: i64 = 60 * 60;

impl SqliteStore {
    /// Tie `step`, which ends at `expires_at`, to the key with thumbprint `jkt`.
    /// Call it before anyone learns of the step.
    pub async fn bind_dpop_step(
        &self,
        step: DpopBoundStep<'_>,
        jkt: &str,
        expires_at: i64,
    ) -> Result<(), AuthError> {
        let (id, jkt) = (step.id(), jkt.to_owned());
        self.with_conn(move |conn| {
            conn.execute(
                "INSERT INTO dpop_key_bindings (id, jkt, expires_at) VALUES (?1, ?2, ?3)",
                params![id, jkt, expires_at.saturating_add(BINDING_GRACE_SECS)],
            )
            .map(|_| ())
            .map_err(sqlite_error)
        })
        .await
    }

    /// Drop the binding of a step that is over.
    pub async fn forget_dpop_step(&self, step: DpopBoundStep<'_>) -> Result<(), AuthError> {
        let id = step.id();
        self.with_conn(move |conn| {
            conn.execute("DELETE FROM dpop_key_bindings WHERE id = ?1", params![id])
                .map(|_| ())
                .map_err(sqlite_error)
        })
        .await
    }

    /// The key `step` is tied to.
    pub async fn dpop_step_key(
        &self,
        step: DpopBoundStep<'_>,
    ) -> Result<Option<String>, AuthError> {
        let id = step.id();
        self.with_conn(move |conn| {
            conn.query_row(
                "SELECT jkt FROM dpop_key_bindings WHERE id = ?1",
                params![id],
                |row| row.get(0),
            )
            .optional()
            .map_err(sqlite_error)
        })
        .await
    }

    /// Tie a refresh token to a key. Rotation keeps the binding.
    pub async fn bind_refresh_token_dpop_key(
        &self,
        refresh_token: &str,
        jkt: &str,
    ) -> Result<(), AuthError> {
        let (hash, jkt) = (hash_token(refresh_token), jkt.to_owned());
        self.with_conn(move |conn| {
            let bound = conn
                .execute(
                    "UPDATE refresh_tokens SET dpop_jkt = ?2
                     WHERE refresh_token_hash = ?1 AND (dpop_jkt IS NULL OR dpop_jkt = ?2)",
                    params![hash, jkt],
                )
                .map_err(sqlite_error)?;
            if bound == 1 {
                Ok(())
            } else {
                Err(AuthError::InvalidGrant("unknown refresh_token".into()))
            }
        })
        .await
    }

    /// The key a refresh token is tied to.
    pub async fn refresh_token_dpop_key(
        &self,
        refresh_token: &str,
    ) -> Result<Option<String>, AuthError> {
        let hash = hash_token(refresh_token);
        self.with_conn(move |conn| {
            conn.query_row(
                "SELECT dpop_jkt FROM refresh_tokens WHERE refresh_token_hash = ?1",
                params![hash],
                |row| row.get(0),
            )
            .optional()
            .map(Option::flatten)
            .map_err(sqlite_error)
        })
        .await
    }
}

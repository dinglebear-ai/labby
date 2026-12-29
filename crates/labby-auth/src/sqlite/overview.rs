//! What the sign-in store holds, told without opening a single secret: names,
//! owners and dates only. The columns with tokens are never read.

use std::collections::BTreeMap;
use std::path::Path;

use rusqlite::{Connection, OpenFlags, OptionalExtension as _};

use super::sqlite_error;
use crate::error::AuthError;

#[cfg(test)]
mod tests;

/// A sign-in to one connected server.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StoredUpstreamSignIn {
    pub upstream: String,
    /// Whom it is kept for: the shared gateway subject or one person's.
    pub subject: String,
    pub scopes: Vec<String>,
    /// Unix seconds.
    pub received_at: i64,
    /// Unix seconds. Labby renews it by then when `renews` is set.
    pub expires_at: i64,
    pub renews: bool,
}

/// A Google account's sign-in, which connected servers may share.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StoredGoogleSignIn {
    pub subject: String,
    pub email: Option<String>,
    pub scopes: Vec<String>,
    /// Unix seconds.
    pub received_at: Option<i64>,
    /// Unix seconds.
    pub expires_at: Option<i64>,
}

/// Someone this Labby has seen sign in, or lets in.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StoredPerson {
    pub email: String,
    /// Unix seconds; `None` when they have not signed in yet.
    pub last_signed_in: Option<i64>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SignInOverview {
    pub upstream: Vec<StoredUpstreamSignIn>,
    pub google: Vec<StoredGoogleSignIn>,
    pub people: Vec<StoredPerson>,
}

/// Read the overview of the store at `path`. A store that does not exist yet
/// holds nothing.
pub fn sign_in_overview(path: &Path) -> Result<SignInOverview, AuthError> {
    if !path.exists() {
        return Ok(SignInOverview::default());
    }
    let connection = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .map_err(sqlite_error)?;
    connection
        .busy_timeout(std::time::Duration::from_secs(2))
        .map_err(sqlite_error)?;
    let google = google(&connection)?;
    Ok(SignInOverview {
        upstream: upstream(&connection)?,
        people: people(&connection)?,
        google,
    })
}

/// Rows of `query`, or none when `table` is newer than the store.
fn rows<T>(
    connection: &Connection,
    table: &str,
    query: &str,
    read: impl FnMut(&rusqlite::Row<'_>) -> rusqlite::Result<T>,
) -> Result<Vec<T>, AuthError> {
    let exists = connection
        .query_row(
            "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?1",
            [table],
            |_| Ok(()),
        )
        .optional()
        .map_err(sqlite_error)?;
    if exists.is_none() {
        return Ok(Vec::new());
    }
    let mut statement = connection.prepare(query).map_err(sqlite_error)?;
    let rows = statement.query_map([], read).map_err(sqlite_error)?;
    rows.collect::<rusqlite::Result<_>>().map_err(sqlite_error)
}

fn scopes(json: &str) -> Vec<String> {
    serde_json::from_str(json).unwrap_or_default()
}

fn upstream(connection: &Connection) -> Result<Vec<StoredUpstreamSignIn>, AuthError> {
    rows(
        connection,
        "upstream_oauth_credentials",
        "SELECT upstream_name, subject, granted_scopes_json, token_received_at,
                access_token_expires_at, refresh_token_present
         FROM upstream_oauth_credentials ORDER BY upstream_name, subject",
        |row| {
            Ok(StoredUpstreamSignIn {
                upstream: row.get(0)?,
                subject: row.get(1)?,
                scopes: scopes(&row.get::<_, String>(2)?),
                received_at: row.get(3)?,
                expires_at: row.get(4)?,
                renews: row.get(5)?,
            })
        },
    )
}

fn google(connection: &Connection) -> Result<Vec<StoredGoogleSignIn>, AuthError> {
    rows(
        connection,
        "google_provider_credentials",
        "SELECT subject, email, granted_scopes_json, token_received_at, access_token_expires_at
         FROM google_provider_credentials ORDER BY email, subject",
        |row| {
            Ok(StoredGoogleSignIn {
                subject: row.get(0)?,
                email: row.get(1)?,
                scopes: scopes(&row.get::<_, String>(2)?),
                received_at: row.get(3)?,
                expires_at: row.get(4)?,
            })
        },
    )
}

fn people(connection: &Connection) -> Result<Vec<StoredPerson>, AuthError> {
    let mut seen: BTreeMap<String, Option<i64>> = BTreeMap::new();
    for (table, query) in [
        ("allowed_users", "SELECT email, NULL FROM allowed_users"),
        (
            "google_provider_credentials",
            "SELECT email, updated_at FROM google_provider_credentials WHERE email IS NOT NULL",
        ),
        (
            "inbound_verified_identities",
            "SELECT email, verified_at FROM inbound_verified_identities",
        ),
        (
            "browser_sessions",
            "SELECT email, created_at FROM browser_sessions WHERE email IS NOT NULL",
        ),
    ] {
        let found = rows(connection, table, query, |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, Option<i64>>(1)?))
        })?;
        for (email, at) in found {
            let email = crate::util::normalize_email(&email);
            if !crate::config::is_plausible_email(&email) {
                continue;
            }
            let last = seen.entry(email).or_default();
            *last = (*last).max(at);
        }
    }
    let mut people: Vec<StoredPerson> = seen
        .into_iter()
        .map(|(email, last_signed_in)| StoredPerson {
            email,
            last_signed_in,
        })
        .collect();
    people.sort_by_key(|person| std::cmp::Reverse(person.last_signed_in));
    Ok(people)
}

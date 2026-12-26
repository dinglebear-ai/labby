//! Transactions that read before they write wait for another writer.
//!
//! Each test holds the write lock on a second connection while the operation
//! starts, then commits. An operation that took its snapshot before the lock is
//! refused at once; one that takes the lock first waits and succeeds.

use std::future::Future;
use std::path::Path;
use std::time::Duration;

use rusqlite::{Connection, params};

use super::{SqliteStore, migrations};
use crate::error::AuthError;
use crate::util::now_unix;

/// How long the other writer stays busy unless the operation fails earlier.
/// Far below the store's busy timeout, so a waiting operation always succeeds.
const HOLD: Duration = Duration::from_millis(500);

/// Run `operation` while another connection holds the write lock with `write`
/// not yet committed, and commit it once the operation had time to reach the
/// lock.
async fn while_another_writer_is_busy<T: Send + 'static>(
    path: &Path,
    write: impl FnOnce(&Connection),
    operation: impl Future<Output = Result<T, AuthError>> + Send + 'static,
) -> Result<T, AuthError> {
    let writer = Connection::open(path).unwrap();
    writer.execute_batch("BEGIN IMMEDIATE").unwrap();
    write(&writer);
    let mut operation = tokio::spawn(operation);
    let early = tokio::time::timeout(HOLD, &mut operation).await;
    writer.execute_batch("COMMIT").unwrap();
    match early {
        Ok(finished) => finished.unwrap(),
        Err(_) => operation.await.unwrap(),
    }
}

fn insert_session(conn: &Connection, id: &str, email: &str) {
    conn.execute(
        "INSERT INTO browser_sessions
           (session_id, subject, email, csrf_token, created_at, expires_at)
         VALUES (?1, 'subject-' || ?1, ?2, 'csrf', 1, ?3)",
        params![id, email, now_unix() + 9_999],
    )
    .unwrap();
}

#[tokio::test]
async fn removing_an_allowed_user_waits_for_a_sign_in_being_saved() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("auth.db");
    let store = SqliteStore::open(path.clone()).await.unwrap();
    store
        .add_allowed_user("leaver@example.com", "admin", "member", now_unix())
        .await
        .unwrap();

    let removing = store.clone();
    let revoked = while_another_writer_is_busy(
        &path,
        |conn| {
            insert_session(conn, "other", "other@example.com");
            insert_session(conn, "leaver", "leaver@example.com");
        },
        async move { removing.remove_allowed_user("leaver@example.com").await },
    )
    .await
    .unwrap();

    // The sign-in that was saved first is seen and ended, the other one stays.
    assert_eq!(revoked.subjects, ["subject-leaver"]);
    assert_eq!(revoked.revoked_sessions, 1);
    assert_eq!(store.list_allowed_users().await.unwrap(), []);
    let conn = Connection::open(&path).unwrap();
    let left: String = conn
        .query_row(
            "SELECT group_concat(session_id) FROM browser_sessions",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(left, "other");
}

#[tokio::test]
async fn binding_the_login_provider_waits_for_another_writer() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("auth.db");
    let store = SqliteStore::open(path.clone()).await.unwrap();

    let binding = store.clone();
    while_another_writer_is_busy(
        &path,
        |conn| insert_session(conn, "other", "other@example.com"),
        async move {
            binding
                .activate_inbound_provider("authelia", "https://auth.example.com", "one", 1)
                .await
        },
    )
    .await
    .unwrap();

    let state = store.inbound_provider_state().await.unwrap();
    assert_eq!(state.config_fingerprint, "one");
}

/// Every version from the one before the first transactional step. The tables
/// and indexes exist already, so `CREATE ... IF NOT EXISTS` only reads, too.
#[tokio::test]
async fn auth_database_upgrades_wait_for_another_writer() {
    let mut upgrades = tokio::task::JoinSet::new();
    for version in 3..migrations::SCHEMA_VERSION {
        upgrades.spawn(async move {
            let root = tempfile::tempdir().unwrap();
            let path = root.path().join("auth.db");
            drop(SqliteStore::open(path.clone()).await.unwrap());
            let conn = Connection::open(&path).unwrap();
            conn.busy_timeout(Duration::from_secs(5)).unwrap();
            conn.pragma_update(None, "user_version", version).unwrap();

            let upgraded = while_another_writer_is_busy(
                &path,
                |conn| insert_session(conn, "other", "other@example.com"),
                async move {
                    tokio::task::spawn_blocking(move || {
                        migrations::run_migrations(&conn)?;
                        conn.query_row("PRAGMA user_version", [], |row| row.get::<_, i64>(0))
                            .map_err(super::sqlite_error)
                    })
                    .await
                    .unwrap()
                },
            )
            .await;
            (version, upgraded)
        });
    }
    let mut refused = upgrades.join_all().await;
    refused.retain(|(_, upgraded)| !matches!(upgraded, Ok(migrations::SCHEMA_VERSION)));
    assert!(refused.is_empty(), "{refused:?}");
}

/// A database stamped v8 without its v6 columns is repaired in a transaction
/// that inspects the schema before it changes it.
#[tokio::test]
async fn auth_database_repair_waits_for_another_writer() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("auth.db");
    drop(SqliteStore::open(path.clone()).await.unwrap());
    let conn = Connection::open(&path).unwrap();
    conn.busy_timeout(Duration::from_secs(5)).unwrap();
    conn.execute_batch(
        "ALTER TABLE refresh_tokens DROP COLUMN refresh_claim_id;
         PRAGMA user_version = 8;",
    )
    .unwrap();

    let (version, repaired) = while_another_writer_is_busy(
        &path,
        |conn| insert_session(conn, "other", "other@example.com"),
        async move {
            tokio::task::spawn_blocking(move || {
                migrations::run_migrations(&conn)?;
                conn.query_row(
                    "SELECT (SELECT user_version FROM pragma_user_version),
                            (SELECT count(*) FROM pragma_table_info('refresh_tokens')
                             WHERE name = 'refresh_claim_id')",
                    [],
                    |row| Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?)),
                )
                .map_err(super::sqlite_error)
            })
            .await
            .unwrap()
        },
    )
    .await
    .unwrap();
    assert_eq!((version, repaired), (migrations::SCHEMA_VERSION, 1));
}

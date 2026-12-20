//! Versioned schema for the session index.

use rusqlite::{Connection, TransactionBehavior};

use crate::{AgentHostError, Result};

/// "LAHS": marks the file as a Labby agent host session index.
const APPLICATION_ID: i64 = 0x4c41_4853;
const SCHEMA_VERSION: i64 = 2;

const V1: &str = "
    CREATE TABLE agent_sessions (
        id TEXT PRIMARY KEY NOT NULL,
        owner TEXT NOT NULL,
        provider TEXT NOT NULL CHECK(provider IN ('claude','codex')),
        account TEXT,
        provider_session_id TEXT,
        working_directories TEXT NOT NULL,
        title TEXT,
        created_at INTEGER NOT NULL,
        updated_at INTEGER NOT NULL);
    CREATE INDEX agent_sessions_owner ON agent_sessions(owner, updated_at DESC, id);
";

/// What a client added to a session (its MCP servers and instructions),
/// sealed with the installation's key.
const V2: &str = "
    CREATE TABLE agent_session_extras (
        id TEXT PRIMARY KEY NOT NULL,
        sealed BLOB NOT NULL);
";

/// Create the schema in an empty file, bring a version 1 file forward, accept
/// a file at the current version, and refuse anything else rather than guess
/// at it.
pub(super) fn migrate(db: &mut Connection) -> Result<()> {
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let version: i64 = tx.pragma_query_value(None, "user_version", |row| row.get(0))?;
    let application: i64 = tx.pragma_query_value(None, "application_id", |row| row.get(0))?;
    let tables: i64 = tx.query_row(
        "SELECT count(*) FROM sqlite_schema WHERE name NOT LIKE 'sqlite_%'",
        [],
        |row| row.get(0),
    )?;
    if version == 0 && application == 0 && tables == 0 {
        tx.execute_batch(V1)?;
        tx.execute_batch(V2)?;
        tx.pragma_update(None, "application_id", APPLICATION_ID)?;
        tx.pragma_update(None, "user_version", SCHEMA_VERSION)?;
    } else if application == APPLICATION_ID && version == 1 {
        tx.execute_batch(V2)?;
        tx.pragma_update(None, "user_version", SCHEMA_VERSION)?;
    } else if application != APPLICATION_ID || version != SCHEMA_VERSION {
        return Err(AgentHostError::Conflict(format!(
            "session index has application_id {application} and schema version {version}, \
             expected {APPLICATION_ID} and {SCHEMA_VERSION}"
        )));
    }
    tx.commit()?;
    Ok(())
}

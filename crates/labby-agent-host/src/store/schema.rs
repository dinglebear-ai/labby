//! Versioned schema for the session index.

use rusqlite::{Connection, TransactionBehavior};

use crate::{AgentHostError, Result};

/// "LAHS": marks the file as a Labby agent host session index.
const APPLICATION_ID: i64 = 0x4c41_4853;
const SCHEMA_VERSION: i64 = 5;

/// What a client added to a session (its MCP servers and instructions),
/// sealed with the installation's key.
const V2: &str = "
    CREATE TABLE agent_session_extras (
        id TEXT PRIMARY KEY NOT NULL,
        sealed BLOB NOT NULL);
";

/// The session table from version 3 on. Any ACP agent configured under
/// `[agent_host.<name>]` is a provider, so the name is checked where it is
/// parsed, not here.
const SESSIONS_V3: &str = "
    CREATE TABLE agent_sessions (
        id TEXT PRIMARY KEY NOT NULL,
        owner TEXT NOT NULL,
        provider TEXT NOT NULL CHECK(length(provider) > 0),
        account TEXT,
        provider_session_id TEXT,
        working_directories TEXT NOT NULL,
        title TEXT,
        created_at INTEGER NOT NULL,
        updated_at INTEGER NOT NULL);
    CREATE INDEX agent_sessions_owner ON agent_sessions(owner, updated_at DESC, id);
";

/// Versions 1 and 2 allowed only Claude and Codex. SQLite cannot drop a CHECK,
/// so the table is rebuilt with its rows.
const V2_TO_V3: &str = "
    ALTER TABLE agent_sessions RENAME TO agent_sessions_v2;
    DROP INDEX IF EXISTS agent_sessions_owner;
";
const V2_TO_V3_ROWS: &str = "
    INSERT INTO agent_sessions SELECT * FROM agent_sessions_v2;
    DROP TABLE agent_sessions_v2;
";

/// Automations and their runs. A run whose `state` is gone is past the history
/// limit; its row still answers for the client request that made it.
pub(super) const V4: &str = "
    CREATE TABLE agent_automations (
        id INTEGER PRIMARY KEY AUTOINCREMENT,
        owner TEXT NOT NULL,
        resource TEXT NOT NULL,
        record TEXT NOT NULL,
        UNIQUE(owner, resource));
    CREATE TABLE agent_automation_runs (
        id INTEGER PRIMARY KEY AUTOINCREMENT,
        resource TEXT NOT NULL UNIQUE,
        owner TEXT NOT NULL,
        automation TEXT NOT NULL,
        request_id TEXT,
        trigger_id TEXT,
        scheduled_for TEXT,
        over INTEGER NOT NULL,
        state TEXT,
        UNIQUE(owner, automation, request_id),
        UNIQUE(owner, automation, trigger_id, scheduled_for));
";

/// The event a run was made of, until the run starts, the address and sealed
/// key of each webhook trigger that has them, and whether a session only reads.
pub(super) const V5: &str = "
    ALTER TABLE agent_automation_runs ADD COLUMN event TEXT;
    ALTER TABLE agent_sessions ADD COLUMN read_only INTEGER NOT NULL DEFAULT 0;
    CREATE TABLE agent_webhooks (
        address TEXT PRIMARY KEY NOT NULL,
        owner TEXT NOT NULL,
        automation TEXT NOT NULL,
        trigger_id TEXT NOT NULL,
        sealed BLOB NOT NULL,
        UNIQUE(owner, automation, trigger_id));
";

/// The agent sessions that only read, which outlive their rows. No version of
/// its own: an earlier build of this version works with the file as before, and
/// what it added is set right here, in both directions.
const READ_ONLY: &str = "
    CREATE TABLE IF NOT EXISTS agent_read_only_sessions (
        provider_session_id TEXT PRIMARY KEY NOT NULL) WITHOUT ROWID;
    CREATE INDEX IF NOT EXISTS agent_read_only_sessions_any_case
        ON agent_read_only_sessions(provider_session_id COLLATE NOCASE);
    INSERT OR IGNORE INTO agent_read_only_sessions
        SELECT provider_session_id FROM agent_sessions
        WHERE read_only AND provider_session_id IS NOT NULL;
    UPDATE agent_sessions SET read_only = 1
        WHERE NOT read_only AND EXISTS (
            SELECT 1 FROM agent_read_only_sessions AS known
            WHERE known.provider_session_id
                = agent_sessions.provider_session_id COLLATE NOCASE);
";

/// Finds the session of an agent's own session id. No version of its own: an
/// older Labby works with the file as before.
const AGENT_SESSION_INDEX: &str = "
    CREATE INDEX IF NOT EXISTS agent_sessions_agent
        ON agent_sessions(provider_session_id, provider);
";

/// Whose an agent session was that no session here has any more. No version of
/// its own either.
const FORMER_OWNERS: &str = "
    CREATE TABLE IF NOT EXISTS agent_session_owners (
        provider_session_id TEXT NOT NULL,
        provider TEXT NOT NULL,
        owner TEXT NOT NULL,
        PRIMARY KEY (provider_session_id, provider)) WITHOUT ROWID;
";

/// What agents said of new sessions, sealed with the installation's key. No
/// version of its own: an older Labby works with the file as before.
const LOOKS: &str = "
    CREATE TABLE IF NOT EXISTS agent_looks (
        owner TEXT NOT NULL,
        provider TEXT NOT NULL,
        account TEXT NOT NULL,
        sealed BLOB NOT NULL,
        PRIMARY KEY(owner, provider, account));
";

/// Create the schema in an empty file, bring an older file forward,
/// accept a file at the current version, and refuse anything else rather than
/// guess at it.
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
        tx.execute_batch(SESSIONS_V3)?;
        tx.execute_batch(V2)?;
        tx.execute_batch(V4)?;
        tx.execute_batch(V5)?;
        tx.pragma_update(None, "application_id", APPLICATION_ID)?;
        tx.pragma_update(None, "user_version", SCHEMA_VERSION)?;
    } else if application == APPLICATION_ID && (1..SCHEMA_VERSION).contains(&version) {
        if version == 1 {
            tx.execute_batch(V2)?;
        }
        if version < 3 {
            tx.execute_batch(V2_TO_V3)?;
            tx.execute_batch(SESSIONS_V3)?;
            tx.execute_batch(V2_TO_V3_ROWS)?;
        }
        if version < 4 {
            tx.execute_batch(V4)?;
        }
        tx.execute_batch(V5)?;
        tx.pragma_update(None, "user_version", SCHEMA_VERSION)?;
    } else if application == APPLICATION_ID && version > SCHEMA_VERSION {
        return Err(AgentHostError::Conflict(format!(
            "a newer Labby has upgraded the session index (`agent-host/sessions.sqlite3` in \
             Labby's data folder) to version {version}, and this one reads up to version \
             {SCHEMA_VERSION}; install the newer Labby again, or move the file aside, which \
             empties the list of chats and keeps the chats with their agents"
        )));
    } else if application != APPLICATION_ID || version != SCHEMA_VERSION {
        return Err(AgentHostError::Conflict(format!(
            "session index has application_id {application} and schema version {version}, \
             expected {APPLICATION_ID} and {SCHEMA_VERSION}"
        )));
    }
    tx.execute_batch(READ_ONLY)?;
    tx.execute_batch(AGENT_SESSION_INDEX)?;
    tx.execute_batch(FORMER_OWNERS)?;
    tx.execute_batch(LOOKS)?;
    tx.commit()?;
    Ok(())
}

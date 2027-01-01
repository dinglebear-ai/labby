//! The file that keeps rules and trusted folders: one SQLite database beside
//! the session index.
//!
//! It is read again for every question. So a rule that was removed, by another
//! process too, answers nothing from then on, and a file that can't be read
//! answers nothing at all.

use std::path::{Path, PathBuf};
use std::time::Duration;

use rusqlite::{Connection, OpenFlags, Row, Transaction, TransactionBehavior, params};

use super::{Folder, Rule};
use crate::{AgentHostError, OwnerId, Result};

/// "LAHR": marks the file as a Labby agent host rule store.
const APPLICATION_ID: i64 = 0x4c41_4852;
const SCHEMA_VERSION: i64 = 1;

const SCHEMA: &str = "
CREATE TABLE approval_rules (
    owner TEXT NOT NULL,
    id TEXT NOT NULL,
    tool TEXT NOT NULL,
    match TEXT NOT NULL,
    is_on INTEGER NOT NULL,
    agent TEXT NOT NULL,
    made_at INTEGER NOT NULL,
    made_in TEXT,
    PRIMARY KEY (owner, id),
    UNIQUE (owner, agent, tool, match)
) WITHOUT ROWID;
CREATE TABLE approval_folders (
    owner TEXT NOT NULL,
    path TEXT NOT NULL,
    is_on INTEGER NOT NULL,
    made_at INTEGER NOT NULL,
    PRIMARY KEY (owner, path)
) WITHOUT ROWID;
CREATE TABLE approval_followed (
    owner TEXT NOT NULL,
    id TEXT NOT NULL,
    tool TEXT NOT NULL,
    match TEXT NOT NULL,
    is_on INTEGER NOT NULL,
    agent TEXT NOT NULL,
    made_at INTEGER NOT NULL,
    made_in TEXT,
    PRIMARY KEY (owner, id)
) WITHOUT ROWID;
";

/// Where a rule is kept.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Kept {
    /// Made on this Labby.
    Here,
    /// Made on the Labby that this one follows.
    Followed,
}

impl Kept {
    const fn table(self) -> &'static str {
        match self {
            Self::Here => "approval_rules",
            Self::Followed => "approval_followed",
        }
    }
}

#[derive(Debug)]
pub(super) struct Store {
    path: PathBuf,
}

fn rule(row: &Row<'_>) -> rusqlite::Result<Rule> {
    Ok(Rule {
        id: row.get(0)?,
        tool: row.get(1)?,
        matches: row.get(2)?,
        on: row.get(3)?,
        agent: row.get(4)?,
        made_at: row.get(5)?,
        made_in: row.get(6)?,
        followed: false,
    })
}

fn connect(path: &Path, mode: OpenFlags) -> Result<Connection> {
    let flags = mode | OpenFlags::SQLITE_OPEN_NO_MUTEX | OpenFlags::SQLITE_OPEN_NOFOLLOW;
    let connection = Connection::open_with_flags(path, flags)?;
    // A question waits for this. The person is asked where it takes longer.
    connection.busy_timeout(Duration::from_millis(500))?;
    Ok(connection)
}

/// Whether the file has the format. `false` for a new one.
fn is_ready(connection: &Connection) -> Result<bool> {
    let version: i64 = connection.pragma_query_value(None, "user_version", |row| row.get(0))?;
    let application: i64 =
        connection.pragma_query_value(None, "application_id", |row| row.get(0))?;
    match (application, version) {
        (0, 0) => Ok(false),
        (APPLICATION_ID, SCHEMA_VERSION) => Ok(true),
        _ => Err(AgentHostError::Conflict(format!(
            "the approval rules were saved by another version of Labby (format {version}, this \
             one reads {SCHEMA_VERSION})"
        ))),
    }
}

impl Store {
    pub(super) fn new(path: PathBuf) -> Self {
        Self { path }
    }

    /// The rules and folders of `owner`. None of either when no rule was ever
    /// saved here.
    pub(super) fn read(&self, owner: &OwnerId) -> Result<(Vec<Rule>, Vec<Folder>)> {
        match std::fs::symlink_metadata(&self.path) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Ok(Default::default());
            }
            other => other?,
        };
        // After a crash in the middle of a change, only a connection that may
        // write can undo it. Where the file is write-protected, this one reads.
        let mut connection = connect(&self.path, OpenFlags::SQLITE_OPEN_READ_WRITE)?;
        let tx = connection.transaction()?;
        if !is_ready(&tx)? {
            return Ok(Default::default());
        }
        let mut rules = rules(&tx, owner, Kept::Here)?;
        let followed = self::rules(&tx, owner, Kept::Followed)?;
        rules.extend(followed.into_iter().map(|rule| Rule {
            followed: true,
            ..rule
        }));
        Ok((rules, folders(&tx, owner)?))
    }

    /// Change the file as one step: all of `change`, or none of it.
    pub(super) fn change<T>(
        &self,
        change: impl FnOnce(&Transaction<'_>) -> Result<T>,
    ) -> Result<T> {
        crate::store::create_private_file(&self.path)?;
        let mut connection = connect(&self.path, OpenFlags::SQLITE_OPEN_READ_WRITE)?;
        let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        if !is_ready(&tx)? {
            tx.execute_batch(SCHEMA)?;
            tx.pragma_update(None, "application_id", APPLICATION_ID)?;
            tx.pragma_update(None, "user_version", SCHEMA_VERSION)?;
        }
        let changed = change(&tx)?;
        tx.commit()?;
        Ok(changed)
    }
}

pub(super) fn rules(tx: &Transaction<'_>, owner: &OwnerId, kept: Kept) -> Result<Vec<Rule>> {
    let mut query = tx.prepare(&format!(
        "SELECT id, tool, match, is_on, agent, made_at, made_in FROM {} WHERE owner = ?1 \
         ORDER BY made_at, id",
        kept.table()
    ))?;
    let found = query.query_map([owner.as_str()], rule)?;
    Ok(found.collect::<rusqlite::Result<_>>()?)
}

pub(super) fn folders(tx: &Transaction<'_>, owner: &OwnerId) -> Result<Vec<Folder>> {
    let mut query = tx.prepare(
        "SELECT path, is_on, made_at FROM approval_folders WHERE owner = ?1 ORDER BY made_at, path",
    )?;
    let found = query.query_map([owner.as_str()], |row| {
        Ok(Folder {
            path: row.get(0)?,
            on: row.get(1)?,
            made_at: row.get(2)?,
        })
    })?;
    Ok(found.collect::<rusqlite::Result<_>>()?)
}

pub(super) fn add_rule(
    tx: &Transaction<'_>,
    owner: &OwnerId,
    kept: Kept,
    rule: &Rule,
) -> Result<()> {
    tx.execute(
        &format!(
            "INSERT INTO {} (owner, id, tool, match, is_on, agent, made_at, made_in) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            kept.table()
        ),
        params![
            owner.as_str(),
            rule.id,
            rule.tool,
            rule.matches,
            rule.on,
            rule.agent,
            rule.made_at,
            rule.made_in
        ],
    )?;
    Ok(())
}

pub(super) fn add_folder(tx: &Transaction<'_>, owner: &OwnerId, folder: &Folder) -> Result<()> {
    tx.execute(
        "INSERT INTO approval_folders (owner, path, is_on, made_at) VALUES (?1, ?2, ?3, ?4)",
        params![owner.as_str(), folder.path, folder.on, folder.made_at],
    )?;
    Ok(())
}

/// Turn a rule on or off. `false` when there is none.
pub(super) fn set_rule(tx: &Transaction<'_>, owner: &OwnerId, id: &str, on: bool) -> Result<bool> {
    let changed = tx.execute(
        "UPDATE approval_rules SET is_on = ?3 WHERE owner = ?1 AND id = ?2",
        params![owner.as_str(), id, on],
    )?;
    Ok(changed > 0)
}

/// Turn a folder on or off. `false` when there is none.
pub(super) fn set_folder(
    tx: &Transaction<'_>,
    owner: &OwnerId,
    path: &str,
    on: bool,
) -> Result<bool> {
    let changed = tx.execute(
        "UPDATE approval_folders SET is_on = ?3 WHERE owner = ?1 AND path = ?2",
        params![owner.as_str(), path, on],
    )?;
    Ok(changed > 0)
}

pub(super) fn remove_rule(tx: &Transaction<'_>, owner: &OwnerId, id: &str) -> Result<bool> {
    let gone = tx.execute(
        "DELETE FROM approval_rules WHERE owner = ?1 AND id = ?2",
        params![owner.as_str(), id],
    )?;
    Ok(gone > 0)
}

pub(super) fn remove_folder(tx: &Transaction<'_>, owner: &OwnerId, path: &str) -> Result<bool> {
    let gone = tx.execute(
        "DELETE FROM approval_folders WHERE owner = ?1 AND path = ?2",
        params![owner.as_str(), path],
    )?;
    Ok(gone > 0)
}

/// Forget every rule that came from a Labby this one followed.
pub(super) fn clear_followed(tx: &Transaction<'_>, owner: &OwnerId) -> Result<()> {
    tx.execute(
        "DELETE FROM approval_followed WHERE owner = ?1",
        [owner.as_str()],
    )?;
    Ok(())
}

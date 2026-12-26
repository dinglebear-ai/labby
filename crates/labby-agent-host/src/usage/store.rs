//! The file that keeps use: one SQLite database beside the session index.
//!
//! Saving is made to be repeated. A row is replaced only by a newer version of
//! itself, so what a crash or a failed save left half known can be saved again
//! and counts once.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;
use std::time::Duration;

use rusqlite::{
    Connection, OpenFlags, OptionalExtension as _, Row, Transaction, TransactionBehavior, params,
};

use super::activity;
use super::counts::{Counts, ModelUse};
use super::recorder::{Batch, CostReading};
use super::row::{Problem, TurnState, UsageRow};
use crate::{AgentHostError, OwnerId, Result};

/// "LAHU": marks the file as a Labby agent host usage store.
const APPLICATION_ID: i64 = 0x4c41_4855;
const SCHEMA_VERSION: i64 = 1;
/// Sessions whose last cost is read back at a start, newest first.
const COSTS_READ: i64 = 10_000;

const SCHEMA: &str = "
CREATE TABLE usage_turns (
    machine TEXT NOT NULL,
    id TEXT NOT NULL,
    rev INTEGER NOT NULL,
    seq INTEGER NOT NULL,
    owner TEXT NOT NULL,
    session TEXT NOT NULL,
    chat TEXT NOT NULL,
    turn TEXT,
    message TEXT,
    subagent INTEGER NOT NULL,
    provider TEXT NOT NULL,
    account TEXT,
    account_home TEXT,
    pool TEXT,
    started_ms INTEGER NOT NULL,
    updated_ms INTEGER NOT NULL,
    state TEXT NOT NULL,
    problem TEXT,
    cost_micros INTEGER,
    PRIMARY KEY (machine, id)
) WITHOUT ROWID;
CREATE UNIQUE INDEX usage_turns_seq ON usage_turns (seq);
CREATE INDEX usage_turns_started ON usage_turns (started_ms);
CREATE INDEX usage_turns_owner ON usage_turns (owner, started_ms);
CREATE INDEX usage_turns_session ON usage_turns (session, started_ms);
CREATE TABLE usage_models (
    machine TEXT NOT NULL,
    id TEXT NOT NULL,
    model TEXT NOT NULL,
    input INTEGER,
    cache_read INTEGER,
    cache_write INTEGER,
    output INTEGER,
    PRIMARY KEY (machine, id, model)
) WITHOUT ROWID;
CREATE TABLE usage_costs (
    session TEXT PRIMARY KEY NOT NULL,
    micros INTEGER NOT NULL,
    at_ms INTEGER NOT NULL
) WITHOUT ROWID;
CREATE TABLE usage_lost (
    id TEXT PRIMARY KEY NOT NULL,
    owner TEXT NOT NULL,
    at_ms INTEGER NOT NULL,
    turns INTEGER NOT NULL
) WITHOUT ROWID;
";

const COLUMNS: &str = "t.machine, t.id, t.rev, t.owner, t.session, t.chat, t.turn, t.subagent, \
     t.provider, t.account, t.account_home, t.pool, t.started_ms, t.updated_ms, t.state, \
     t.problem, t.cost_micros, m.model, m.input, m.cache_read, m.cache_write, m.output, t.message";

/// Open or create the store at `path` for writing.
pub(super) fn open(path: &Path) -> Result<Connection> {
    crate::store::create_private_file(path)?;
    let mut connection = connect(path, OpenFlags::SQLITE_OPEN_READ_WRITE)?;
    // A report being read then does not hold up a turn being saved.
    connection.pragma_update(None, "journal_mode", "WAL")?;
    connection.pragma_update(None, "synchronous", "NORMAL")?;
    migrate(&mut connection)?;
    Ok(connection)
}

/// Open the store at `path` to read a report from it.
pub(super) fn open_to_read(path: &Path) -> Result<Connection> {
    connect(path, OpenFlags::SQLITE_OPEN_READ_ONLY)
}

fn connect(path: &Path, mode: OpenFlags) -> Result<Connection> {
    let flags = mode | OpenFlags::SQLITE_OPEN_NO_MUTEX | OpenFlags::SQLITE_OPEN_NOFOLLOW;
    let connection = Connection::open_with_flags(path, flags)?;
    connection.busy_timeout(Duration::from_secs(2))?;
    Ok(connection)
}

fn migrate(connection: &mut Connection) -> Result<()> {
    let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let version: i64 = tx.pragma_query_value(None, "user_version", |row| row.get(0))?;
    let application: i64 = tx.pragma_query_value(None, "application_id", |row| row.get(0))?;
    if version == 0 && application == 0 {
        tx.execute_batch(SCHEMA)?;
        tx.pragma_update(None, "application_id", APPLICATION_ID)?;
        tx.pragma_update(None, "user_version", SCHEMA_VERSION)?;
    } else if application != APPLICATION_ID || version != SCHEMA_VERSION {
        return Err(AgentHostError::Conflict(format!(
            "it was written by another version of Labby (format {version}, this one reads \
             {SCHEMA_VERSION})"
        )));
    }
    // Not part of the format: a Labby that does not know it leaves it alone.
    tx.execute_batch(
        "CREATE TABLE IF NOT EXISTS usage_copied (
             labby TEXT NOT NULL,
             owner TEXT NOT NULL,
             seq INTEGER NOT NULL,
             PRIMARY KEY (labby, owner)
         ) WITHOUT ROWID;",
    )?;
    activity::store::create(&tx)?;
    // Not part of the format: a Labby that does not know it leaves it alone,
    // and its newer readings then have another time.
    tx.execute_batch(
        "CREATE TABLE IF NOT EXISTS usage_cost_starts (
             session TEXT PRIMARY KEY NOT NULL,
             at_ms INTEGER NOT NULL,
             starts TEXT NOT NULL
         ) WITHOUT ROWID;",
    )?;
    tx.commit()?;
    Ok(())
}

/// Up to which change `labby` has `owner`'s rows.
pub(super) fn copied_until(connection: &Connection, labby: &str, owner: &OwnerId) -> Result<i64> {
    let seq = connection
        .query_row(
            "SELECT seq FROM usage_copied WHERE labby = ?1 AND owner = ?2",
            params![labby, owner.as_str()],
            |row| row.get(0),
        )
        .optional()?;
    Ok(seq.unwrap_or_default())
}

/// Note that `labby` has `owner`'s rows up to `seq`.
pub(super) fn set_copied(
    connection: &Connection,
    labby: &str,
    owner: &OwnerId,
    seq: i64,
) -> Result<()> {
    connection.execute(
        "INSERT OR REPLACE INTO usage_copied (labby, owner, seq) VALUES (?1, ?2, ?3)",
        params![labby, owner.as_str(), seq],
    )?;
    Ok(())
}

/// Bring the store to where this run starts: save what the last run left
/// behind, and mark its turns that never ended. `live` are the rows of this
/// run. Returns the last cost of each session.
pub(super) fn begin(
    connection: &mut Connection,
    machine: &str,
    left_behind: &Batch,
    live: &HashSet<String>,
) -> Result<BTreeMap<String, CostReading>> {
    let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    save_in(&tx, left_behind)?;
    activity::store::begin(&tx)?;
    let open: Vec<String> = {
        let mut query =
            tx.prepare("SELECT id FROM usage_turns WHERE machine = ?1 AND state = 'open'")?;
        let ids = query.query_map([machine], |row| row.get(0))?;
        ids.collect::<rusqlite::Result<_>>()?
    };
    let mut seq = last_seq(&tx)?;
    let cut_short: Vec<_> = open.iter().filter(|id| !live.contains(*id)).collect();
    for id in &cut_short {
        seq += 1;
        tx.execute(
            "UPDATE usage_turns SET rev = rev + 1, seq = ?3,
                 state = CASE WHEN turn IS NULL THEN 'ended' ELSE 'interrupted' END
             WHERE machine = ?1 AND id = ?2",
            params![machine, id, seq],
        )?;
    }
    let costs = {
        let mut query = tx.prepare(
            "SELECT c.session, c.micros, c.at_ms, s.starts FROM usage_costs AS c
             LEFT JOIN usage_cost_starts AS s ON s.session = c.session AND s.at_ms = c.at_ms
             ORDER BY c.at_ms DESC LIMIT ?1",
        )?;
        let rows = query.query_map([COSTS_READ], |row| {
            let starts: Option<String> = row.get(3)?;
            let reading = CostReading {
                micros: row.get(1)?,
                at_ms: row.get(2)?,
                // Not known is fine, and shows as such.
                starts: starts
                    .and_then(|starts| serde_json::from_str(&starts).ok())
                    .unwrap_or_default(),
            };
            Ok((row.get(0)?, reading))
        })?;
        rows.collect::<rusqlite::Result<_>>()?
    };
    tx.commit()?;
    if !cut_short.is_empty() {
        tracing::warn!(
            surface = "agent_host",
            turns = cut_short.len(),
            "Labby stopped while these turns ran, so some of their token use may be missing"
        );
    }
    Ok(costs)
}

/// Save `batch`, all or nothing.
pub(super) fn save(connection: &mut Connection, batch: &Batch) -> Result<()> {
    let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    save_in(&tx, batch)?;
    tx.commit()?;
    Ok(())
}

fn save_in(tx: &Transaction<'_>, batch: &Batch) -> Result<()> {
    save_rows(tx, &batch.rows)?;
    for (session, reading) in &batch.costs {
        tx.prepare_cached(
            "INSERT INTO usage_costs (session, micros, at_ms) VALUES (?1, ?2, ?3)
             ON CONFLICT (session) DO UPDATE SET micros = excluded.micros, at_ms = excluded.at_ms
             WHERE excluded.at_ms >= usage_costs.at_ms",
        )?
        .execute(params![session, reading.micros, reading.at_ms])?;
        tx.prepare_cached(
            "INSERT INTO usage_cost_starts (session, at_ms, starts) VALUES (?1, ?2, ?3)
             ON CONFLICT (session) DO UPDATE SET at_ms = excluded.at_ms, starts = excluded.starts
             WHERE excluded.at_ms >= usage_cost_starts.at_ms",
        )?
        .execute(params![
            session,
            reading.at_ms,
            serde_json::to_string(&reading.starts)?
        ])?;
    }
    for lost in &batch.lost {
        tx.prepare_cached(
            "INSERT INTO usage_lost (id, owner, at_ms, turns) VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT (id) DO UPDATE SET turns = max(turns, excluded.turns)",
        )?
        .execute(params![lost.id, lost.owner, lost.at_ms, lost.turns])?;
    }
    activity::store::save_in(tx, &batch.activity)
}

fn last_seq(tx: &Transaction<'_>) -> Result<i64> {
    let last = tx.query_row("SELECT coalesce(max(seq), 0) FROM usage_turns", [], |row| {
        row.get(0)
    })?;
    Ok(last)
}

/// Save rows, leaving out those that are no newer than what is there. Returns
/// how many were saved.
fn save_rows(tx: &Transaction<'_>, rows: &[UsageRow]) -> Result<usize> {
    let mut seq = last_seq(tx)?;
    let mut saved = 0;
    for row in rows {
        let changed = tx
            .prepare_cached(
                "INSERT INTO usage_turns (machine, id, rev, seq, owner, session, chat, turn,
                     subagent, provider, account, account_home, pool, started_ms, updated_ms,
                     state, problem, cost_micros, message)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16,
                     ?17, ?18, ?19)
                 ON CONFLICT (machine, id) DO UPDATE SET rev = excluded.rev, seq = excluded.seq,
                     pool = excluded.pool, updated_ms = excluded.updated_ms,
                     account_home = CASE WHEN excluded.account IS usage_turns.account
                         THEN excluded.account_home ELSE usage_turns.account_home END,
                     state = excluded.state, problem = excluded.problem,
                     cost_micros = excluded.cost_micros, message = excluded.message
                 WHERE excluded.rev > usage_turns.rev AND excluded.owner = usage_turns.owner",
            )?
            .execute(params![
                row.machine,
                row.id,
                row.rev,
                seq + 1,
                row.owner,
                row.session,
                row.chat,
                row.turn,
                row.subagent,
                row.provider,
                row.account,
                row.account_home,
                row.pool,
                row.started_ms,
                row.updated_ms,
                row.state.as_str(),
                row.problem.map(Problem::as_str),
                row.cost_micros,
                row.message,
            ])?;
        if changed == 0 {
            continue;
        }
        seq += 1;
        saved += 1;
        tx.prepare_cached("DELETE FROM usage_models WHERE machine = ?1 AND id = ?2")?
            .execute([&row.machine, &row.id])?;
        for entry in &row.models {
            let count = |count: Option<u64>| count.map(|count| i64::try_from(count).unwrap_or(0));
            tx.prepare_cached(
                "INSERT INTO usage_models (machine, id, model, input, cache_read, cache_write,
                     output) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            )?
            .execute(params![
                row.machine,
                row.id,
                entry.model.as_deref().unwrap_or_default(),
                count(entry.counts.input),
                count(entry.counts.cache_read),
                count(entry.counts.cache_write),
                count(entry.counts.output),
            ])?;
        }
    }
    Ok(saved)
}

/// Save rows another machine wrote.
pub(super) fn save_copies(connection: &mut Connection, rows: &[UsageRow]) -> Result<usize> {
    let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let saved = save_rows(&tx, rows)?;
    tx.commit()?;
    Ok(saved)
}

/// `machine`'s own rows of `owner` that changed after `cursor`, oldest change
/// first, and the cursor after them.
pub(super) fn rows_since(
    connection: &Connection,
    machine: &str,
    owner: &OwnerId,
    cursor: i64,
    limit: usize,
) -> Result<(Vec<UsageRow>, i64)> {
    let mut query = connection.prepare(&format!(
        "SELECT {COLUMNS}, t.seq FROM
             (SELECT * FROM usage_turns WHERE seq > ?1 AND machine = ?2 AND owner = ?3
              ORDER BY seq LIMIT ?4) AS t
         LEFT JOIN usage_models AS m ON m.machine = t.machine AND m.id = t.id
         ORDER BY t.seq, m.model"
    ))?;
    let limit = i64::try_from(limit).unwrap_or(i64::MAX);
    let mut rows = query.query(params![cursor, machine, owner.as_str(), limit])?;
    let mut last = cursor;
    let mut found = Vec::new();
    collect(
        &mut rows,
        |row| found.push(row),
        |row| {
            last = row.get("seq")?;
            Ok(())
        },
    )?;
    Ok((found, last))
}

/// `machine`'s own rows of one of `owner`'s chats, the newest `limit` of them,
/// oldest first.
pub(super) fn of_session(
    connection: &Connection,
    machine: &str,
    owner: &OwnerId,
    session: &str,
    limit: usize,
) -> Result<Vec<UsageRow>> {
    let mut query = connection.prepare(&format!(
        "SELECT {COLUMNS} FROM
             (SELECT * FROM usage_turns WHERE session = ?1 AND machine = ?2 AND owner = ?3
              AND state <> 'void' ORDER BY started_ms DESC LIMIT ?4) AS t
         LEFT JOIN usage_models AS m ON m.machine = t.machine AND m.id = t.id
         ORDER BY t.started_ms, t.id, m.model"
    ))?;
    let limit = i64::try_from(limit).unwrap_or(i64::MAX);
    let mut rows = query.query(params![session, machine, owner.as_str(), limit])?;
    let mut found = Vec::new();
    collect(&mut rows, |row| found.push(row), |_| Ok(()))?;
    Ok(found)
}

/// The newest of Claude's turns whose cost is known, oldest first.
pub(super) fn priced(connection: &Connection) -> Result<Vec<UsageRow>> {
    let mut query = connection.prepare(&format!(
        "SELECT {COLUMNS} FROM
             (SELECT * FROM usage_turns WHERE provider = 'claude' AND cost_micros > 0
              ORDER BY seq DESC LIMIT 200) AS t
         JOIN usage_models AS m ON m.machine = t.machine AND m.id = t.id
         ORDER BY t.seq, m.model"
    ))?;
    let mut rows = query.query([])?;
    let mut found = Vec::new();
    collect(&mut rows, |row| found.push(row), |_| Ok(()))?;
    Ok(found)
}

/// Give every row that started in a time span to `each`. Only `owner`'s when
/// given.
pub(super) fn read(
    connection: &Connection,
    owner: Option<&OwnerId>,
    since_ms: i64,
    until_ms: i64,
    each: impl FnMut(UsageRow),
) -> Result<()> {
    let mut query = connection.prepare(&format!(
        "SELECT {COLUMNS} FROM usage_turns AS t
         LEFT JOIN usage_models AS m ON m.machine = t.machine AND m.id = t.id
         WHERE t.started_ms >= ?1 AND t.started_ms < ?2 AND t.state <> 'void' {}
         ORDER BY t.started_ms, t.machine, t.id, m.model",
        owner.map_or("AND ?3 IS NULL", |_| "AND t.owner = ?3")
    ))?;
    let owner = owner.map(OwnerId::as_str);
    let mut rows = query.query(params![since_ms, until_ms, owner])?;
    collect(&mut rows, each, |_| Ok(()))
}

/// Put the lines of a join of turns and models together.
fn collect(
    rows: &mut rusqlite::Rows<'_>,
    mut each: impl FnMut(UsageRow),
    mut seen: impl FnMut(&Row<'_>) -> Result<()>,
) -> Result<()> {
    let mut open: Option<UsageRow> = None;
    while let Some(row) = rows.next()? {
        seen(row)?;
        let is_next = open.as_ref().is_none_or(|open| {
            row.get_ref(1).ok().and_then(|id| id.as_str().ok()) != Some(open.id.as_str())
                || row.get_ref(0).ok().and_then(|id| id.as_str().ok()) != Some(&open.machine)
        });
        if is_next && let Some(done) = open.replace(turn_of(row)?) {
            each(done);
        }
        if let (Some(open), Some(entry)) = (&mut open, model_of(row)?) {
            open.models.push(entry);
        }
    }
    if let Some(done) = open {
        each(done);
    }
    Ok(())
}

fn turn_of(row: &Row<'_>) -> Result<UsageRow> {
    let state: String = row.get(14)?;
    let problem: Option<String> = row.get(15)?;
    Ok(UsageRow {
        machine: row.get(0)?,
        id: row.get(1)?,
        rev: row.get(2)?,
        owner: row.get(3)?,
        session: row.get(4)?,
        chat: row.get(5)?,
        turn: row.get(6)?,
        message: row.get(22)?,
        subagent: row.get(7)?,
        provider: row.get(8)?,
        account: row.get(9)?,
        account_home: row.get(10)?,
        pool: row.get(11)?,
        started_ms: row.get(12)?,
        updated_ms: row.get(13)?,
        state: TurnState::parse(&state)
            .ok_or_else(|| AgentHostError::Conflict(format!("it has a turn in state {state:?}")))?,
        problem: problem.as_deref().and_then(Problem::parse),
        cost_micros: row.get(16)?,
        models: Vec::new(),
    })
}

fn model_of(row: &Row<'_>) -> Result<Option<ModelUse>> {
    let Some(model) = row.get::<_, Option<String>>(17)? else {
        return Ok(None);
    };
    let count = |at: usize| -> Result<Option<u64>> {
        let count: Option<i64> = row.get(at)?;
        Ok(count.and_then(|count| u64::try_from(count).ok()))
    };
    Ok(Some(ModelUse {
        model: Some(model).filter(|model| !model.is_empty()),
        counts: Counts {
            input: count(18)?,
            cache_read: count(19)?,
            cache_write: count(20)?,
            output: count(21)?,
        },
    }))
}

/// When the first turn on record started, and the turns lost in a time span,
/// each with its id.
pub(super) fn extent(
    connection: &Connection,
    owner: Option<&OwnerId>,
    since_ms: i64,
    until_ms: i64,
) -> Result<(Option<i64>, HashMap<String, i64>)> {
    let owner = owner.map(OwnerId::as_str);
    let first = connection.query_row(
        "SELECT min(started_ms) FROM usage_turns
         WHERE state <> 'void' AND (?1 IS NULL OR owner = ?1)",
        [owner],
        |row| row.get(0),
    )?;
    let mut query = connection.prepare(
        "SELECT id, turns FROM usage_lost
         WHERE at_ms >= ?1 AND at_ms < ?2 AND (?3 IS NULL OR owner = ?3)",
    )?;
    let lost = query.query_map(params![since_ms, until_ms, owner], |row| {
        Ok((row.get(0)?, row.get(1)?))
    })?;
    Ok((first, lost.collect::<rusqlite::Result<_>>()?))
}

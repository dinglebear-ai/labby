//! The tables for how turns go, in the file that keeps token use.
//!
//! They are made when they are missing and are not part of that file's format:
//! a Labby that does not know them leaves them alone.

use std::collections::HashSet;

use rusqlite::types::Value as Sql;
use rusqlite::{Connection, OptionalExtension as _, Row, Transaction, TransactionBehavior, params};

use super::{Batch, EventKind, Reason, TurnOutcome};
use crate::{OwnerId, Result};

const DAY_MS: i64 = 24 * 60 * 60 * 1000;
/// Older records are deleted. No report goes further back.
pub(in crate::usage) const KEEP_MS: i64 = 400 * DAY_MS;
/// Turns deleted in one go, so that a chat's turn never waits long for it.
const PRUNED: i64 = 1_000;
/// How often old records are looked for.
pub(in crate::usage) const PRUNE_EVERY_MS: i64 = 60 * 60 * 1000;

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS activity_turns (
    id INTEGER PRIMARY KEY,
    rev INTEGER NOT NULL,
    owner TEXT NOT NULL,
    session TEXT NOT NULL,
    agent_session TEXT NOT NULL,
    turn TEXT NOT NULL,
    subagent INTEGER NOT NULL,
    provider TEXT NOT NULL,
    account TEXT,
    model TEXT,
    started_ms INTEGER NOT NULL,
    ended_ms INTEGER,
    state TEXT NOT NULL,
    reason TEXT,
    resumed INTEGER NOT NULL,
    ran_ms INTEGER NOT NULL,
    waited_ms INTEGER NOT NULL,
    questions INTEGER NOT NULL,
    tools INTEGER NOT NULL,
    tools_failed INTEGER NOT NULL,
    tools_denied INTEGER NOT NULL,
    tool_ms INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS activity_turns_started ON activity_turns (started_ms);
CREATE INDEX IF NOT EXISTS activity_turns_owner ON activity_turns (owner, started_ms);
CREATE INDEX IF NOT EXISTS activity_turns_session ON activity_turns (session, started_ms);
CREATE INDEX IF NOT EXISTS activity_turns_running ON activity_turns (state)
    WHERE state = 'running';
CREATE INDEX IF NOT EXISTS activity_turns_further ON activity_turns (agent_session)
    WHERE agent_session <> session;
CREATE TABLE IF NOT EXISTS activity_tools (
    turn INTEGER NOT NULL,
    tool TEXT NOT NULL,
    calls INTEGER NOT NULL,
    failed INTEGER NOT NULL,
    denied INTEGER NOT NULL,
    ms INTEGER NOT NULL,
    PRIMARY KEY (turn, tool)
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS activity_events (
    id INTEGER PRIMARY KEY,
    at_ms INTEGER NOT NULL,
    owner TEXT NOT NULL,
    session TEXT,
    provider TEXT,
    account TEXT,
    kind TEXT NOT NULL,
    reason TEXT,
    to_account TEXT,
    amount INTEGER
);
CREATE INDEX IF NOT EXISTS activity_events_at ON activity_events (at_ms);
CREATE INDEX IF NOT EXISTS activity_events_session ON activity_events (session, at_ms);
";

pub(in crate::usage) fn create(tx: &Transaction<'_>) -> Result<()> {
    tx.execute_batch(SCHEMA)?;
    Ok(())
}

/// Mark the turns that ran when the last run stopped. None of this run is
/// saved yet.
pub(in crate::usage) fn begin(tx: &Transaction<'_>) -> Result<()> {
    tx.execute(
        "UPDATE activity_turns SET rev = rev + 1, state = ?1, reason = ?2 WHERE state = ?3",
        [
            TurnOutcome::Interrupted.as_str(),
            Reason::LabbyStopped.as_str(),
            TurnOutcome::Running.as_str(),
        ],
    )?;
    Ok(())
}

pub(in crate::usage) fn save_in(tx: &Transaction<'_>, batch: &Batch) -> Result<()> {
    for row in &batch.turns {
        let sum = |of: fn(&super::ToolUse) -> i64| row.tools.values().map(of).sum::<i64>();
        let changed = tx
            .prepare_cached(
                "INSERT INTO activity_turns (id, rev, owner, session, agent_session, turn,
                     subagent, provider, account, model, started_ms, ended_ms, state, reason,
                     resumed, ran_ms, waited_ms, questions, tools, tools_failed, tools_denied,
                     tool_ms)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16,
                     ?17, ?18, ?19, ?20, ?21, ?22)
                 ON CONFLICT (id) DO UPDATE SET rev = excluded.rev, account = excluded.account,
                     ended_ms = excluded.ended_ms, state = excluded.state,
                     reason = excluded.reason, resumed = excluded.resumed,
                     ran_ms = excluded.ran_ms, waited_ms = excluded.waited_ms,
                     questions = excluded.questions, tools = excluded.tools,
                     tools_failed = excluded.tools_failed, tools_denied = excluded.tools_denied,
                     tool_ms = excluded.tool_ms
                 WHERE excluded.rev > activity_turns.rev",
            )?
            .execute(params![
                row.id,
                row.rev,
                row.owner,
                row.session,
                row.agent_session,
                row.turn,
                row.subagent,
                row.provider,
                row.account,
                row.model,
                row.started_ms,
                row.ended_ms,
                row.state.as_str(),
                row.reason.map(Reason::as_str),
                row.resumed,
                row.ran_ms,
                row.waited_ms,
                row.questions,
                sum(|tool| tool.calls),
                sum(|tool| tool.failed),
                sum(|tool| tool.denied),
                sum(|tool| tool.ms),
            ])?;
        if changed == 0 {
            continue;
        }
        for (name, tool) in &row.tools {
            tx.prepare_cached(
                "INSERT OR REPLACE INTO activity_tools (turn, tool, calls, failed, denied, ms)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            )?
            .execute(params![
                row.id,
                name,
                tool.calls,
                tool.failed,
                tool.denied,
                tool.ms
            ])?;
        }
    }
    for event in &batch.events {
        tx.prepare_cached(
            "INSERT INTO activity_events (id, at_ms, owner, session, provider, account, kind,
                 reason, to_account, amount)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
             ON CONFLICT (id) DO UPDATE SET amount = max(amount, excluded.amount)",
        )?
        .execute(params![
            event.id,
            event.at_ms,
            event.owner,
            event.session,
            event.provider,
            event.account,
            event.kind.as_str(),
            event.reason.map(Reason::as_str),
            event.to_account,
            event.amount,
        ])?;
    }
    Ok(())
}

/// Delete some of the records from before `before_ms`. Returns whether more
/// can be left.
pub(in crate::usage) fn prune(connection: &mut Connection, before_ms: i64) -> Result<bool> {
    let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    tx.execute(
        "DELETE FROM activity_tools WHERE turn IN
             (SELECT id FROM activity_turns WHERE started_ms < ?1 ORDER BY started_ms LIMIT ?2)",
        [before_ms, PRUNED],
    )?;
    let turns = tx.execute(
        "DELETE FROM activity_turns WHERE id IN
             (SELECT id FROM activity_turns WHERE started_ms < ?1 ORDER BY started_ms LIMIT ?2)",
        [before_ms, PRUNED],
    )?;
    let events = tx.execute(
        "DELETE FROM activity_events WHERE id IN
             (SELECT id FROM activity_events WHERE at_ms < ?1 ORDER BY at_ms LIMIT ?2)",
        [before_ms, PRUNED],
    )?;
    tx.commit()?;
    let full = |deleted: usize| i64::try_from(deleted).is_ok_and(|deleted| deleted == PRUNED);
    Ok(full(turns) || full(events))
}

// ── Reading ────────────────────────────────────────────────────────────

/// Which records to read. Everything a person can choose is a parameter.
#[derive(Debug, Clone, Default)]
pub(super) struct Filter {
    pub(super) since_ms: i64,
    pub(super) until_ms: i64,
    /// Column and value. `None` is a record without one.
    pub(super) only: Vec<(&'static str, Option<String>)>,
    /// Only turns that called this tool.
    pub(super) tool: Option<String>,
}

impl Filter {
    /// The filter as SQL, with its parameters added to `values`. `time` is the
    /// column with the time. Columns a table does not have are given in
    /// `without`.
    fn sql(&self, time: &str, without: &[&str], values: &mut Vec<Sql>) -> String {
        let mut add = |value: Sql| {
            values.push(value);
            values.len()
        };
        let mut text = format!(
            "{time} >= ?{} AND {time} < ?{}",
            add(self.since_ms.into()),
            add(self.until_ms.into())
        );
        let only = self.only.iter();
        for (column, value) in only.filter(|(column, _)| !without.contains(column)) {
            match value {
                Some(value) => {
                    text.push_str(&format!(" AND {column} = ?{}", add(value.clone().into())));
                }
                None => text.push_str(&format!(" AND {column} IS NULL")),
            }
        }
        if let Some(tool) = &self.tool
            && !without.contains(&"tool")
        {
            text.push_str(&format!(
                " AND id IN (SELECT turn FROM activity_tools WHERE tool = ?{})",
                add(tool.clone().into())
            ));
        }
        text
    }

    /// Whether it asks for something that only a turn has.
    fn is_of_turns(&self) -> bool {
        self.tool.is_some() || (self.only.iter()).any(|(column, _)| OF_TURNS.contains(column))
    }
}

/// What a turn has and an event does not.
const OF_TURNS: [&str; 5] = ["model", "tool", "state", "reason", "subagent"];

/// One turn, with what a report needs of it.
pub(super) struct Turn {
    pub(super) owner: String,
    pub(super) session: String,
    pub(super) subagent: bool,
    pub(super) provider: String,
    pub(super) account: Option<String>,
    pub(super) model: Option<String>,
    pub(super) started_ms: i64,
    /// Whether its end is known, and so all its times.
    pub(super) ended: bool,
    pub(super) state: TurnOutcome,
    pub(super) reason: Option<Reason>,
    pub(super) resumed: u64,
    pub(super) ran_ms: u64,
    pub(super) waited_ms: u64,
    pub(super) questions: u64,
    pub(super) tools: u64,
    pub(super) tools_failed: u64,
    pub(super) tools_denied: u64,
    pub(super) tool_ms: u64,
}

/// A state or reason that a newer Labby wrote reads as the nearest one here.
fn state_of(name: &str) -> TurnOutcome {
    TurnOutcome::parse(name).unwrap_or(TurnOutcome::Interrupted)
}

fn reason_from(row: &Row<'_>, at: usize) -> rusqlite::Result<Option<Reason>> {
    let name: Option<String> = row.get(at)?;
    Ok(name.map(|name| Reason::parse(&name).unwrap_or(Reason::Other)))
}

/// A sum that a file from elsewhere cannot make negative.
fn count(row: &Row<'_>, at: usize) -> rusqlite::Result<u64> {
    Ok(u64::try_from(row.get::<_, i64>(at)?).unwrap_or(0))
}

const TURN: &str = "owner, session, subagent, provider, account, model, started_ms, state, reason, \
     resumed, ran_ms, waited_ms, questions, tools, tools_failed, tools_denied, tool_ms, \
     ended_ms IS NOT NULL";

fn turn_of(row: &Row<'_>) -> rusqlite::Result<Turn> {
    Ok(Turn {
        owner: row.get(0)?,
        session: row.get(1)?,
        subagent: row.get(2)?,
        provider: row.get(3)?,
        account: row.get(4)?,
        model: row.get(5)?,
        started_ms: row.get(6)?,
        state: state_of(&row.get::<_, String>(7)?),
        reason: reason_from(row, 8)?,
        resumed: count(row, 9)?,
        ran_ms: count(row, 10)?,
        waited_ms: count(row, 11)?,
        questions: count(row, 12)?,
        tools: count(row, 13)?,
        tools_failed: count(row, 14)?,
        tools_denied: count(row, 15)?,
        tool_ms: count(row, 16)?,
        ended: row.get(17)?,
    })
}

/// Give each turn that `filter` lets through to `each`.
pub(super) fn turns(
    connection: &Connection,
    filter: &Filter,
    mut each: impl FnMut(Turn),
) -> Result<()> {
    let mut values = Vec::new();
    let wanted = filter.sql("started_ms", &[], &mut values);
    let mut query =
        connection.prepare(&format!("SELECT {TURN} FROM activity_turns WHERE {wanted}"))?;
    let mut rows = query.query(rusqlite::params_from_iter(values))?;
    while let Some(row) = rows.next()? {
        each(turn_of(row)?);
    }
    Ok(())
}

/// The time of one line of `activity_tools` and the calls it is of. They are
/// known once the turn's end is.
const TOOL_TIME: &str = "CASE WHEN a.ended_ms IS NULL THEN 0 ELSE t.ms END";
const TOOLS_TIMED: &str = "CASE WHEN a.ended_ms IS NULL THEN 0 ELSE t.calls - t.denied END";

fn tool_of(row: &Row<'_>) -> rusqlite::Result<(String, [u64; 5])> {
    let counts = [
        count(row, 1)?,
        count(row, 2)?,
        count(row, 3)?,
        count(row, 4)?,
        count(row, 5)?,
    ];
    Ok((row.get(0)?, counts))
}

/// What each tool did in the turns that `filter` lets through: its name, calls,
/// failures, refusals, time and the calls that time is of.
pub(super) fn tools(connection: &Connection, filter: &Filter) -> Result<Vec<(String, [u64; 5])>> {
    let mut values = Vec::new();
    let wanted = filter.sql("started_ms", &[], &mut values);
    let mut query = connection.prepare(&format!(
        "SELECT t.tool, sum(t.calls), sum(t.failed), sum(t.denied), sum({TOOL_TIME}),
             sum({TOOLS_TIMED})
         FROM activity_turns AS a CROSS JOIN activity_tools AS t ON t.turn = a.id
         WHERE {wanted} GROUP BY t.tool"
    ))?;
    let rows = query.query_map(rusqlite::params_from_iter(values), tool_of)?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// Something that happened to an agent, as it is read.
pub(super) struct Event {
    pub(super) at_ms: i64,
    pub(super) owner: String,
    pub(super) session: Option<String>,
    pub(super) provider: Option<String>,
    pub(super) account: Option<String>,
    pub(super) kind: EventKind,
    pub(super) reason: Option<Reason>,
    pub(super) to_account: Option<String>,
    pub(super) amount: Option<i64>,
}

/// Give each event that `filter` lets through to `each`, the newest first and
/// at most `limit`. An event has no turn, so a filter that only turns can pass
/// lets through those of the sessions with such turns. Lost records are left to
/// [`lost`].
pub(super) fn events(
    connection: &Connection,
    filter: &Filter,
    limit: usize,
    mut each: impl FnMut(Event),
) -> Result<()> {
    let mut values = Vec::new();
    let mut wanted = filter.sql("at_ms", &OF_TURNS, &mut values);
    wanted.push_str(&format!(" AND kind <> '{}'", EventKind::Lost.as_str()));
    if filter.is_of_turns() {
        let turns = filter.sql("started_ms", &[], &mut values);
        wanted.push_str(&format!(
            " AND session IN (SELECT session FROM activity_turns WHERE {turns})"
        ));
    }
    let limit = i64::try_from(limit).unwrap_or(i64::MAX);
    let mut query = connection.prepare(&format!(
        "SELECT at_ms, session, provider, account, kind, reason, to_account, amount,
             owner
         FROM activity_events WHERE {wanted} ORDER BY at_ms DESC LIMIT {limit}"
    ))?;
    let mut rows = query.query(rusqlite::params_from_iter(values))?;
    while let Some(row) = rows.next()? {
        // One of a newer Labby says nothing to this one.
        let Some(kind) = EventKind::parse(&row.get::<_, String>(4)?) else {
            continue;
        };
        each(Event {
            at_ms: row.get(0)?,
            session: row.get(1)?,
            provider: row.get(2)?,
            account: row.get(3)?,
            kind,
            reason: reason_from(row, 5)?,
            to_account: row.get(6)?,
            amount: row.get(7)?,
            owner: row.get(8)?,
        });
    }
    Ok(())
}

/// How many records were lost in the time and of the people that `filter` lets
/// through. Nothing else is known of them, so nothing else leaves one out.
pub(super) fn lost(connection: &Connection, filter: &Filter) -> Result<u64> {
    let theirs = Filter {
        since_ms: filter.since_ms,
        until_ms: filter.until_ms,
        only: (filter.only.iter())
            .filter(|(column, _)| *column == "owner")
            .cloned()
            .collect(),
        tool: None,
    };
    let mut values = Vec::new();
    let wanted = theirs.sql("at_ms", &[], &mut values);
    let lost = connection.query_row(
        &format!(
            "SELECT coalesce(sum(coalesce(amount, 1)), 0) FROM activity_events
             WHERE kind = '{}' AND {wanted}",
            EventKind::Lost.as_str()
        ),
        rusqlite::params_from_iter(values),
        |row| count(row, 0),
    )?;
    Ok(lost)
}

/// The sessions that only run a further chat of another one.
pub(in crate::usage) fn further(connection: &Connection) -> Result<HashSet<String>> {
    let mut query = connection.prepare(
        "SELECT DISTINCT agent_session FROM activity_turns WHERE agent_session <> session",
    )?;
    let rows = query.query_map([], |row| row.get(0))?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// When the first turn on record started.
pub(super) fn first(connection: &Connection, owner: Option<&OwnerId>) -> Result<Option<i64>> {
    let first = connection
        .query_row(
            &format!(
                "SELECT started_ms FROM activity_turns {} ORDER BY started_ms LIMIT 1",
                owner.map_or("WHERE ?1 IS NULL", |_| "WHERE owner = ?1")
            ),
            [owner.map(OwnerId::as_str)],
            |row| row.get(0),
        )
        .optional()?;
    Ok(first)
}

/// The newest `limit` turns of one session, newest first, each with its id,
/// its tokens and cost where they are known, and its end.
pub(super) struct SessionTurn {
    pub(super) id: i64,
    pub(super) turn: Turn,
    pub(super) ended_ms: Option<i64>,
    /// A newer record is of the same turn, and has its tokens and cost.
    pub(super) went_on: bool,
    pub(super) tokens: Option<u64>,
    pub(super) cost_micros: Option<u64>,
}

pub(super) fn of_session(
    connection: &Connection,
    machine: &str,
    filter: &Filter,
    limit: usize,
) -> Result<Vec<SessionTurn>> {
    let mut values = Vec::new();
    let wanted = filter.sql("started_ms", &[], &mut values);
    values.push(Sql::from(machine.to_owned()));
    let machine = values.len();
    let limit = i64::try_from(limit).unwrap_or(i64::MAX);
    // The same turn's token use, which can be in more rows than one: one for
    // each account that it ran under.
    let mut query = connection.prepare(&format!(
        "SELECT {TURN}, id, ended_ms,
             (SELECT sum(coalesce(m.input, 0) + coalesce(m.cache_read, 0)
                     + coalesce(m.cache_write, 0) + coalesce(m.output, 0))
              FROM usage_turns AS u JOIN usage_models AS m ON m.machine = u.machine AND m.id = u.id
              WHERE u.session = a.agent_session AND u.turn = a.turn AND u.machine = ?{machine}
                  AND u.owner = a.owner AND u.state <> 'void'
                  AND coalesce(m.input, m.cache_read, m.cache_write, m.output) IS NOT NULL),
             (SELECT sum(u.cost_micros) FROM usage_turns AS u
              WHERE u.session = a.agent_session AND u.turn = a.turn AND u.machine = ?{machine}
                  AND u.owner = a.owner AND u.state <> 'void'),
             EXISTS (SELECT 1 FROM activity_turns AS n
                 WHERE n.session = a.session AND n.agent_session = a.agent_session
                     AND n.turn = a.turn AND n.owner = a.owner
                     AND (n.started_ms, n.id) > (a.started_ms, a.id))
         FROM (SELECT * FROM activity_turns WHERE {wanted}
               ORDER BY started_ms DESC, id DESC LIMIT {limit}) AS a
         ORDER BY started_ms DESC, id DESC"
    ))?;
    let rows = query.query_map(rusqlite::params_from_iter(values), |row| {
        let known = |at: usize| -> rusqlite::Result<Option<u64>> {
            let sum: Option<i64> = row.get(at)?;
            Ok(sum.and_then(|sum| u64::try_from(sum).ok()))
        };
        let went_on = row.get(22)?;
        Ok(SessionTurn {
            turn: turn_of(row)?,
            id: row.get(18)?,
            ended_ms: row.get(19)?,
            tokens: if went_on { None } else { known(20)? },
            cost_micros: if went_on { None } else { known(21)? },
            went_on,
        })
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// What each tool did in the turn `id`.
pub(super) fn tools_of(connection: &Connection, id: i64) -> Result<Vec<(String, [u64; 5])>> {
    let mut query = connection.prepare_cached(&format!(
        "SELECT t.tool, t.calls, t.failed, t.denied, {TOOL_TIME}, {TOOLS_TIMED}
         FROM activity_turns AS a JOIN activity_tools AS t ON t.turn = a.id WHERE a.id = ?1"
    ))?;
    let rows = query.query_map([id], tool_of)?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// The tokens and the cost in micros of all that `session` ran, its further
/// chats included, whose agents have sessions of their own.
pub(super) fn used_by(
    connection: &Connection,
    machine: &str,
    owner: Option<&OwnerId>,
    session: &str,
) -> Result<(Option<u64>, Option<u64>)> {
    const THEIRS: &str = "u.machine = ?1 AND (?2 IS NULL OR u.owner = ?2) AND u.state <> 'void'
        AND (u.session = ?3 OR u.session IN
            (SELECT agent_session FROM activity_turns WHERE session = ?3))";
    let sum = |what: &str| -> Result<Option<u64>> {
        let owner = owner.map(OwnerId::as_str);
        let sum: Option<i64> =
            connection.query_row(what, params![machine, owner, session], |row| row.get(0))?;
        Ok(sum.and_then(|sum| u64::try_from(sum).ok()))
    };
    let tokens = sum(&format!(
        "SELECT sum(coalesce(m.input, 0) + coalesce(m.cache_read, 0)
             + coalesce(m.cache_write, 0) + coalesce(m.output, 0))
         FROM usage_turns AS u JOIN usage_models AS m ON m.machine = u.machine AND m.id = u.id
         WHERE {THEIRS} AND coalesce(m.input, m.cache_read, m.cache_write, m.output) IS NOT NULL"
    ))?;
    let cost = sum(&format!(
        "SELECT sum(u.cost_micros) FROM usage_turns AS u WHERE {THEIRS}"
    ))?;
    Ok((tokens, cost))
}

//! Automations and their runs, beside the session index.
//!
//! A run is claimed in one transaction with its automation, and the table
//! allows one run for each occurrence of a trigger and each client request, so
//! neither can start twice, whatever stops in between.

use rusqlite::{Connection, OptionalExtension, Transaction, params};

use super::SqliteSessionStore;
use crate::host::automations::{AutomationRecord, RUN_HISTORY_LIMIT, RunRecord};
use crate::{OwnerId, Result};

fn put(db: &Connection, record: &AutomationRecord) -> Result<()> {
    db.execute(
        "INSERT INTO agent_automations (owner, resource, record) VALUES (?1, ?2, ?3)
         ON CONFLICT(owner, resource) DO UPDATE SET record = excluded.record",
        params![
            record.owner.as_str(),
            record.resource,
            serde_json::to_string(record)?
        ],
    )?;
    Ok(())
}

fn insert_run(db: &Connection, run: &RunRecord) -> Result<()> {
    let trigger = run.trigger();
    db.execute(
        "INSERT INTO agent_automation_runs
            (resource, owner, automation, request_id, trigger_id, scheduled_for, over, state)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
        params![
            run.state.resource,
            run.owner.as_str(),
            run.state.automation,
            run.request_id,
            trigger.map(|origin| &origin.trigger_id),
            trigger.and_then(|origin| origin.scheduled_for.as_ref()),
            run.is_over(),
            serde_json::to_string(&run.state)?,
        ],
    )?;
    Ok(())
}

/// Forget the runs past the history limit. A client can still send the request
/// of one again, so that much of it stays.
fn prune(tx: &Transaction<'_>, owner: &str, automation: &str) -> Result<()> {
    let old = "owner = ?1 AND automation = ?2 AND over AND state IS NOT NULL AND id <= (
        SELECT id FROM agent_automation_runs
        WHERE owner = ?1 AND automation = ?2 AND over AND state IS NOT NULL
        ORDER BY id DESC LIMIT 1 OFFSET ?3)";
    let limit = i64::try_from(RUN_HISTORY_LIMIT).unwrap_or(i64::MAX);
    tx.execute(
        &format!("DELETE FROM agent_automation_runs WHERE request_id IS NULL AND {old}"),
        params![owner, automation, limit],
    )?;
    tx.execute(
        &format!("UPDATE agent_automation_runs SET state = NULL WHERE {old}"),
        params![owner, automation, limit],
    )?;
    Ok(())
}

/// What `read` makes of a row, or nothing when it cannot: one damaged row
/// does not stop the other automations.
fn readable<R, T>(
    row: rusqlite::Result<R>,
    read: impl FnOnce(R) -> serde_json::Result<T>,
) -> Option<Result<T>> {
    let row = match row {
        Ok(row) => row,
        Err(error) => return Some(Err(error.into())),
    };
    read(row)
        .inspect_err(|error| {
            tracing::error!(
                surface = "agent_host",
                action = "automation.load",
                category = ?error.classify(),
                "left out an automation or run that cannot be read"
            );
        })
        .ok()
        .map(Ok)
}

impl SqliteSessionStore {
    async fn transact<T: Send + 'static>(
        &self,
        work: impl FnOnce(&Transaction<'_>) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        self.run(move |db| {
            // The connection's mutex is held, so no other transaction is open.
            let tx = db.unchecked_transaction()?;
            let done = work(&tx)?;
            tx.commit()?;
            Ok(done)
        })
        .await
    }

    /// Every automation, oldest first, and the runs kept for them, oldest
    /// first.
    pub(crate) async fn load_automations(&self) -> Result<(Vec<AutomationRecord>, Vec<RunRecord>)> {
        self.run(|db| {
            let mut query = db.prepare("SELECT record FROM agent_automations ORDER BY id")?;
            let records = query
                .query_map([], |row| row.get::<_, String>(0))?
                .filter_map(|record| readable(record, |record| serde_json::from_str(&record)))
                .collect::<Result<_>>()?;
            let mut query = db.prepare(
                "SELECT owner, request_id, state FROM agent_automation_runs
                 WHERE state IS NOT NULL ORDER BY id",
            )?;
            let runs = query
                .query_map([], |row| {
                    Ok((row.get(0)?, row.get(1)?, row.get::<_, String>(2)?))
                })?
                .filter_map(|row| {
                    readable(row, |(owner, request_id, state): (String, _, _)| {
                        Ok(RunRecord {
                            owner: OwnerId::new(owner),
                            request_id,
                            state: serde_json::from_str(&state)?,
                        })
                    })
                })
                .collect::<Result<_>>()?;
            Ok((records, runs))
        })
        .await
    }

    pub(crate) async fn put_automation(&self, record: &AutomationRecord) -> Result<()> {
        let record = record.clone();
        self.run(move |db| put(db, &record)).await
    }

    /// Remove an automation and its runs.
    pub(crate) async fn delete_automation(&self, owner: &OwnerId, resource: &str) -> Result<()> {
        let key = [owner.as_str().to_owned(), resource.to_owned()];
        self.transact(move |tx| {
            for (table, column) in [
                ("agent_automation_runs", "automation"),
                ("agent_automations", "resource"),
            ] {
                tx.execute(
                    &format!("DELETE FROM {table} WHERE owner = ?1 AND {column} = ?2"),
                    [&key[0], &key[1]],
                )?;
            }
            Ok(())
        })
        .await
    }

    /// Store a new run, and with it what it changed in its automation. Fails
    /// when the occurrence or the request already has one.
    pub(crate) async fn claim_run(
        &self,
        run: &RunRecord,
        record: Option<&AutomationRecord>,
    ) -> Result<()> {
        let (run, record) = (run.clone(), record.cloned());
        self.transact(move |tx| {
            insert_run(tx, &run)?;
            record.map_or(Ok(()), |record| put(tx, &record))
        })
        .await
    }

    /// Store where a run is now.
    pub(crate) async fn put_run(&self, run: &RunRecord) -> Result<()> {
        let run = run.clone();
        self.transact(move |tx| {
            tx.execute(
                "UPDATE agent_automation_runs SET over = ?2, state = ?3 WHERE resource = ?1",
                params![
                    run.state.resource,
                    run.is_over(),
                    serde_json::to_string(&run.state)?
                ],
            )?;
            if run.is_over() {
                prune(tx, run.owner.as_str(), &run.state.automation)?;
            }
            Ok(())
        })
        .await
    }

    /// The run a client's request made, also one no longer kept.
    pub(crate) async fn requested_run(
        &self,
        owner: &OwnerId,
        automation: &str,
        request_id: &str,
    ) -> Result<Option<String>> {
        let key = [
            owner.as_str().to_owned(),
            automation.to_owned(),
            request_id.to_owned(),
        ];
        self.run(move |db| {
            Ok(db
                .query_row(
                    "SELECT resource FROM agent_automation_runs
                     WHERE owner = ?1 AND automation = ?2 AND request_id = ?3",
                    [&key[0], &key[1], &key[2]],
                    |row| row.get(0),
                )
                .optional()?)
        })
        .await
    }
}

#[cfg(test)]
impl SqliteSessionStore {
    /// Fail every later change to a run, as a full disk would.
    pub(crate) async fn refuse_run_changes(&self, refuse: bool) {
        let sql = if refuse {
            "CREATE TRIGGER refuse BEFORE UPDATE ON agent_automation_runs
             BEGIN SELECT RAISE(ABORT, 'disk full'); END"
        } else {
            "DROP TRIGGER refuse"
        };
        self.run(move |db| Ok(db.execute_batch(sql)?))
            .await
            .unwrap();
    }
}

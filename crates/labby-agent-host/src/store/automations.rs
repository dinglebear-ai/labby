//! Automations and their runs, beside the session index.
//!
//! A run is claimed in one transaction with its automation, and the table
//! allows one run for each occurrence of a trigger and each client request, so
//! neither can start twice, whatever stops in between.

use std::sync::Arc;

use rusqlite::{Connection, OptionalExtension, Transaction, params};

use super::SqliteSessionStore;
use crate::accounts::SecretSealer;
use crate::host::automations::{AutomationRecord, RUN_HISTORY_LIMIT, RunRecord};
use crate::{AgentHostError, OwnerId, Result, SecretValue};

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
            (resource, owner, automation, request_id, trigger_id, scheduled_for, over, state,
             event)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
        params![
            run.state.resource,
            run.owner.as_str(),
            run.state.automation,
            run.request_id,
            trigger.map(|origin| &origin.trigger_id),
            trigger.and_then(|origin| origin.scheduled_for.as_ref()),
            run.is_over(),
            serde_json::to_string(&run.state)?,
            run.event.as_ref().map(serde_json::to_string).transpose()?,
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
/// does not stop the other automations. The row begins with its resource, and
/// `next` says what its owner can do.
fn readable<R, T>(
    row: rusqlite::Result<(String, R)>,
    next: &str,
    read: impl FnOnce(R) -> serde_json::Result<T>,
) -> Option<Result<T>> {
    let (resource, row) = match row {
        Ok(row) => row,
        Err(error) => return Some(Err(error.into())),
    };
    read(row)
        .inspect_err(|error| {
            tracing::error!(
                surface = "agent_host",
                action = "automation.load",
                %resource,
                category = ?error.classify(),
                next,
                "left out an automation or run whose row in sessions.sqlite3 is damaged"
            );
        })
        .ok()
        .map(Ok)
}

#[cfg(test)]
pub(super) fn load(db: &Connection) -> Result<(Vec<AutomationRecord>, Vec<RunRecord>)> {
    load_observed(db).map(|(records, runs, _)| (records, runs))
}

fn load_observed(db: &Connection) -> Result<(Vec<AutomationRecord>, Vec<RunRecord>, bool)> {
    // A retained dedup tombstone contains no run outcome. Existing history
    // pruning and damaged-row tolerance remain unchanged; neither can be
    // interpreted as a complete ledger for rolling settlement.
    let mut incomplete = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM agent_automation_runs WHERE state IS NULL)",
        [],
        |row| row.get::<_, bool>(0),
    )?;
    let mut query = db.prepare("SELECT resource, record FROM agent_automations ORDER BY id")?;
    let records = query
        .query_map([], |row| Ok((row.get(0)?, row.get::<_, String>(1)?)))?
        .filter_map(|row| {
            let next = "it does not run; create it again if it is still needed";
            let observed = readable(row, next, |record| serde_json::from_str(&record));
            incomplete |= observed.is_none();
            observed
        })
        .collect::<Result<_>>()?;
    let mut query = db.prepare(
        "SELECT resource, owner, request_id, state, event FROM agent_automation_runs
         WHERE state IS NOT NULL ORDER BY id",
    )?;
    let runs = query
        .query_map([], |row| {
            Ok((
                row.get(0)?,
                (
                    row.get(1)?,
                    row.get(2)?,
                    row.get::<_, String>(3)?,
                    row.get(4)?,
                ),
            ))
        })?
        .filter_map(|row| {
            let observed = readable(
                row,
                "it does not start or go on; run its automation again if that is needed",
                |(owner, request_id, state, event): (String, _, _, Option<String>)| {
                    let event = event.map(|event| serde_json::from_str(&event));
                    Ok(RunRecord {
                        owner: OwnerId::new(owner),
                        request_id,
                        state: serde_json::from_str(&state)?,
                        event: event.transpose()?,
                        answered: None,
                    })
                },
            );
            incomplete |= observed.is_none();
            observed
        })
        .collect::<Result<_>>()?;
    Ok((records, runs, incomplete))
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
    #[cfg(test)]
    pub(crate) async fn load_automations(&self) -> Result<(Vec<AutomationRecord>, Vec<RunRecord>)> {
        self.run(load).await
    }

    /// Same tolerated catalogue recovery, with explicit loss-of-evidence
    /// observation for owners. A false flag is not a whole-source proof.
    pub(crate) async fn load_automations_observed(
        &self,
    ) -> Result<(Vec<AutomationRecord>, Vec<RunRecord>, bool)> {
        self.run(load_observed).await
    }

    pub(crate) async fn put_automation(&self, record: &AutomationRecord) -> Result<()> {
        let record = record.clone();
        self.transact(move |tx| {
            put(tx, &record)?;
            // A webhook that is gone does not come back with its old key.
            let ids: Vec<&str> = record.webhooks().map(|kept| kept.id.as_str()).collect();
            tx.execute(
                "DELETE FROM agent_webhooks WHERE owner = ?1 AND automation = ?2
                 AND trigger_id NOT IN (SELECT value FROM json_each(?3))",
                params![
                    record.owner.as_str(),
                    record.resource,
                    serde_json::to_string(&ids)?
                ],
            )?;
            Ok(())
        })
        .await
    }

    /// Remove an automation and its runs.
    pub(crate) async fn delete_automation(&self, owner: &OwnerId, resource: &str) -> Result<()> {
        let key = [owner.as_str().to_owned(), resource.to_owned()];
        self.transact(move |tx| {
            for (table, column) in [
                ("agent_automation_runs", "automation"),
                ("agent_webhooks", "automation"),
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

    /// Store where a run is now. The stored event goes when `run` has none.
    pub(crate) async fn put_run(&self, run: &RunRecord) -> Result<()> {
        self.put_run_with_observation(run, false).await.map(|_| ())
    }

    /// Report whether the unique stored run row actually received the write.
    /// A missing row remains tolerated by the existing caller, but cannot be
    /// a receipt that the corresponding terminal outcome was persisted.
    pub(crate) async fn put_run_observed(&self, run: &RunRecord) -> Result<bool> {
        self.put_run_with_observation(run, true).await
    }

    async fn put_run_with_observation(&self, run: &RunRecord, observe: bool) -> Result<bool> {
        let run = run.clone();
        self.transact(move |tx| {
            let updated = tx.execute(
                "UPDATE agent_automation_runs SET over = ?2, state = ?3,
                 event = CASE WHEN ?4 THEN event END WHERE resource = ?1",
                params![
                    run.state.resource,
                    run.is_over(),
                    serde_json::to_string(&run.state)?,
                    run.event.is_some()
                ],
            )?;
            if run.is_over() {
                prune(tx, run.owner.as_str(), &run.state.automation)?;
            }
            // Pruning in the same transaction can remove the row or leave only
            // a dedup tombstone. Neither proves a retained terminal receipt.
            // Observation failure does not change the existing update result.
            let retained = observe
                && updated == 1
                && tx
                    .query_row(
                        "SELECT EXISTS(SELECT 1 FROM agent_automation_runs
                 WHERE resource = ?1 AND owner = ?2 AND automation = ?3
                 AND state IS NOT NULL AND over = ?4)",
                        params![
                            run.state.resource,
                            run.owner.as_str(),
                            run.state.automation,
                            run.is_over()
                        ],
                        |row| row.get::<_, bool>(0),
                    )
                    .unwrap_or(false);
            Ok(retained)
        })
        .await
    }

    /// Keep a run's event no longer.
    pub(crate) async fn forget_event(&self, resource: &str) -> Result<()> {
        let resource = resource.to_owned();
        self.transact(move |tx| {
            tx.execute(
                "UPDATE agent_automation_runs SET event = NULL WHERE resource = ?1",
                params![resource],
            )?;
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

/// Binds a sealed key to its address.
const WEBHOOK_AAD: &str = "labby-agent-host/webhook/v1:";

/// A webhook trigger that has an address, and the key its sender signs with.
pub(crate) struct Webhook {
    pub(crate) owner: OwnerId,
    pub(crate) automation: String,
    pub(crate) trigger_id: String,
    pub(crate) key: SecretValue,
}

impl SqliteSessionStore {
    fn webhook_sealer(&self) -> Result<Arc<dyn SecretSealer>> {
        self.sealer.clone().ok_or_else(|| {
            AgentHostError::Conflict("this host has no key to seal webhook keys with".to_owned())
        })
    }

    /// Give a trigger a key in place of the one before, and return its address,
    /// which stays the same.
    pub(crate) async fn put_webhook(&self, webhook: Webhook) -> Result<String> {
        let sealer = self.webhook_sealer()?;
        self.transact(move |tx| {
            let (owner, automation) = (webhook.owner.as_str(), &webhook.automation);
            let known = tx
                .query_row(
                    "SELECT address FROM agent_webhooks
                     WHERE owner = ?1 AND automation = ?2 AND trigger_id = ?3",
                    params![owner, automation, webhook.trigger_id],
                    |row| row.get(0),
                )
                .optional()?;
            let address = known.unwrap_or_else(|| uuid::Uuid::new_v4().simple().to_string());
            let aad = format!("{WEBHOOK_AAD}{address}");
            let sealed = sealer.seal(aad.as_bytes(), webhook.key.expose().as_bytes())?;
            tx.execute(
                "INSERT INTO agent_webhooks (address, owner, automation, trigger_id, sealed)
                 VALUES (?1, ?2, ?3, ?4, ?5)
                 ON CONFLICT(address) DO UPDATE SET sealed = excluded.sealed",
                params![address, owner, automation, webhook.trigger_id, sealed],
            )?;
            Ok(address)
        })
        .await
    }

    pub(crate) async fn webhook(&self, address: &str) -> Result<Option<Webhook>> {
        let sealer = self.webhook_sealer()?;
        let address = address.to_owned();
        self.run(move |db| {
            let row = db
                .query_row(
                    "SELECT owner, automation, trigger_id, sealed FROM agent_webhooks
                     WHERE address = ?1",
                    [&address],
                    |row| {
                        let sealed: Vec<u8> = row.get(3)?;
                        Ok((row.get::<_, String>(0)?, row.get(1)?, row.get(2)?, sealed))
                    },
                )
                .optional()?;
            row.map(|(owner, automation, trigger_id, sealed)| {
                let aad = format!("{WEBHOOK_AAD}{address}");
                Ok(Webhook {
                    owner: OwnerId::new(owner),
                    automation,
                    trigger_id,
                    key: sealer.open(aad.as_bytes(), &sealed)?,
                })
            })
            .transpose()
        })
        .await
    }
}

#[cfg(test)]
impl SqliteSessionStore {
    /// Fail to store new runs, as a full disk would.
    pub(crate) async fn refuse_runs(&self, refuse: bool) {
        let sql = if refuse {
            "CREATE TRIGGER refuse_new BEFORE INSERT ON agent_automation_runs
             BEGIN SELECT RAISE(FAIL, 'disk full'); END"
        } else {
            "DROP TRIGGER refuse_new"
        };
        self.run(move |db| Ok(db.execute_batch(sql)?))
            .await
            .unwrap();
    }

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

//! Who uses how many tokens.
//!
//! The mapper hands over what an agent reports, and the host tells when a turn
//! starts and ends. `recorder` turns that into one row for each turn and
//! account, in memory. A task saves changed rows to a file of their own
//! (`store`), and `report` adds them up.
//!
//! - **A chat never waits for this.** Recording is a change in memory. When
//!   saving fails, the task tries again after a pause that doubles up to a
//!   minute, and until then keeps what waits in a file beside the database, so
//!   that a restart does not lose it.
//! - **Nothing counts twice.** A row has a random id and a revision, and only a
//!   newer revision replaces it. Reports of a chat's history that an agent
//!   replays never get here.
//! - **Not known is not zero.** A turn whose agent did not say what it used is
//!   kept as such.
//! - **Counts and ids only.** No prompt, reply, title or path is stored, and
//!   none is logged.
//!
//! What an account has left of its plan is another matter, and the provider's
//! to say: see [`crate::accounts::Accounts::usage`].

mod activity;
mod counts;
mod recorder;
mod report;
mod row;
mod store;

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use jiff::Timestamp;
use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::sync::Notify;
use tokio::time::Instant;

pub use activity::report::{
    Activity, ActivityBucket, ActivityDimension, ActivityGroup, ActivityQuery, ActivityReport,
    AgentEvent, AgentEvents, Lengths, ReasonCount, SessionActivity, SessionReport, ToolCount,
    TurnActivity,
};
pub use activity::{EventKind, Reason, TurnOutcome};
pub use counts::{Counts, ModelUse};
pub(crate) use counts::{all_zero, of_prompt, sum};
pub use report::{Bucket, Dimension, Group, MAX_GROUPS, Query, Recording, Report, Use};
pub use row::{Problem, TurnState, UsageRow};

use crate::accounts::Accounts;
use crate::{AccountId, AgentHostError, OwnerId, Result, SessionId};
pub(crate) use activity::{Event, LeftAlone, OpenTurn, Spot, Step};
use recorder::{Batch, MAX_ROWS, Recorder};
pub(crate) use recorder::{Ending, Place};

/// Most rows handed over or taken in one go.
pub const MAX_COPIED: usize = 500;

/// Changes are gathered this long before they are saved.
const GATHER: Duration = Duration::from_millis(250);
/// While saving fails, how often what waits is written to its file.
const SET_ASIDE: Duration = Duration::from_secs(2);
const FIRST_PAUSE: Duration = Duration::from_secs(1);
const LONGEST_PAUSE: Duration = Duration::from_secs(60);
/// Asking for an account's pool must not hold up saving.
const POOL_TIMEOUT: Duration = Duration::from_secs(2);
/// How far another Labby's clock may be ahead before the log says so.
const CLOCK_SKEW_MS: i64 = 5 * 60 * 1000;
/// Largest file of rows set aside that is read back.
const MAX_ASIDE_BYTES: u64 = 64 * 1024 * 1024;

/// Records and reports token use. Clones share one recorder.
#[derive(Clone)]
pub struct Usage {
    inner: Arc<Inner>,
}

struct Inner {
    machine: String,
    database: PathBuf,
    aside: PathBuf,
    accounts: Option<Arc<Accounts>>,
    recorder: Mutex<Recorder>,
    changed: Arc<Notify>,
    /// Held while saving, so two saves never cross.
    saving: Arc<tokio::sync::Mutex<Saver>>,
    health: Mutex<Health>,
    lookups: Mutex<Lookups>,
}

impl Drop for Inner {
    fn drop(&mut self) {
        // Its saving task then sees that it is gone.
        self.changed.notify_one();
    }
}

#[derive(Default)]
struct Saver {
    /// `None` until the store could be opened, and after it failed.
    connection: Option<Connection>,
    /// This run's first save has been made.
    begun: bool,
    /// What the last run could not save.
    left_behind: Batch,
    /// Each session's last cost from earlier runs, for the recorder.
    costs: BTreeMap<String, recorder::CostReading>,
    /// Turns of earlier runs whose tokens and cost are known, for the recorder.
    priced: Vec<UsageRow>,
    /// When old records of activity are deleted next.
    prune_at: i64,
}

/// How looking up the pools of accounts goes.
#[derive(Default)]
struct Lookups {
    failures: u32,
    /// The next try is on its way.
    is_due: bool,
}

#[derive(Default)]
struct Health {
    failing_since: Option<Timestamp>,
    failures: u32,
    message: Option<String>,
    /// Setting rows aside failed too.
    aside_failed: bool,
    /// The set aside file holds something.
    is_aside: bool,
}

/// Rows of one person for another Labby, and where to go on from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UsageBatch {
    /// The rows, oldest change first.
    pub rows: Vec<UsageRow>,
    /// Give this as the next call's cursor once the rows have arrived.
    pub cursor: i64,
}

impl std::fmt::Debug for Usage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Usage")
            .field("machine", &self.inner.machine)
            .finish_non_exhaustive()
    }
}

fn now_ms() -> i64 {
    Timestamp::now().as_millisecond()
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Usage {
    /// Start recording to `usage.sqlite3` in `folder`, which must be private
    /// to the installation. `machine` is the installation's id. A file that
    /// cannot be opened is tried again later, so this always gives a recorder.
    /// Must be called in a Tokio runtime.
    pub async fn start(folder: &Path, machine: &str, accounts: Option<Arc<Accounts>>) -> Self {
        let usage = Self {
            inner: Arc::new(Inner {
                machine: machine.to_owned(),
                database: folder.join("usage.sqlite3"),
                aside: folder.join("usage-waiting.json"),
                accounts,
                recorder: Mutex::new(Recorder::new(machine.to_owned())),
                changed: Arc::default(),
                saving: Arc::default(),
                health: Mutex::default(),
                lookups: Mutex::default(),
            }),
        };
        let left_behind = usage.read_aside().await;
        usage.inner.saving.lock().await.left_behind = left_behind;
        usage.save().await;
        let recorder = Arc::downgrade(&usage.inner);
        let changed = Arc::clone(&usage.inner.changed);
        let mut retry = usage.pause();
        tokio::spawn(async move {
            loop {
                // Holds no recorder while it waits, so that dropping the last
                // one ends the task.
                let is_time = match retry {
                    None => {
                        changed.notified().await;
                        tokio::time::sleep(GATHER).await;
                        true
                    }
                    Some(retry) => tokio::select! {
                        () = tokio::time::sleep_until(retry) => true,
                        () = changed.notified() => {
                            tokio::time::sleep(SET_ASIDE).await;
                            false
                        }
                    },
                };
                let Some(inner) = recorder.upgrade() else {
                    return;
                };
                let usage = Self { inner };
                if is_time {
                    usage.save().await;
                    retry = usage.pause();
                } else {
                    // Saving failed: leave the store alone until the pause is
                    // over, but keep what comes in meanwhile safe.
                    let saver = usage.inner.saving.lock().await;
                    usage.set_aside(&saver.left_behind).await;
                }
            }
        });
        usage
    }

    /// This machine's installation id, as it is in its rows.
    #[must_use]
    pub fn machine(&self) -> &str {
        &self.inner.machine
    }

    // ── Recording ──────────────────────────────────────────────────────

    fn record(&self, change: impl FnOnce(&mut Recorder, i64)) {
        let waiting = {
            let mut recorder = lock(&self.inner.recorder);
            change(&mut recorder, now_ms());
            !recorder.batch_is_empty()
        };
        if waiting {
            self.inner.changed.notify_one();
        }
    }

    /// A session with no history began.
    pub(crate) fn fresh(&self, session: &str) {
        self.record(|recorder, now| recorder.fresh(session, now));
    }

    /// A session's Claude started, for the first time or again, so its next
    /// cost may count from another total.
    pub(crate) fn restarted(&self, session: &str) {
        self.record(|recorder, _| recorder.restarted(session));
    }

    /// A turn started or goes on.
    pub(crate) fn started(&self, at: &Place<'_>) {
        self.record(|recorder, now| recorder.started(at, now));
    }

    /// A turn ended.
    pub(crate) fn ended(&self, at: &Place<'_>, how: Ending) {
        self.record(|recorder, now| recorder.ended(at, how, now));
    }

    /// The agent reported one model call's tokens.
    pub(crate) fn call(&self, at: &Place<'_>, model: Option<&str>, usage: &Value) {
        self.record(|recorder, now| recorder.call(at, model, usage, now));
    }

    /// The agent answered a prompt.
    pub(crate) fn answered(&self, at: &Place<'_>, result: &Value, stopped: bool) {
        self.record(|recorder, now| recorder.answered(at, result, stopped, now));
    }

    /// The agent's id of the last message it sent in a turn.
    pub(crate) fn said(&self, at: &Place<'_>, message: &str) {
        self.record(|recorder, now| recorder.said(at, message, now));
    }

    /// The agent said what the session has cost so far.
    pub(crate) fn cost(&self, at: &Place<'_>, cost: &Value) {
        self.record(|recorder, now| recorder.cost(at, cost, now));
    }

    /// Something happened in `chat`, which now `waits` for a person or not.
    pub(crate) fn step(&self, at: &Spot<'_>, chat: &str, step: Option<Step<'_>>, waits: bool) {
        self.record(|recorder, now| recorder.activity.step(at, chat, step, waits, now));
    }

    /// Something happened to a session's agent.
    pub(crate) fn event(&self, at: &Spot<'_>, event: Event<'_>) {
        self.record(|recorder, now| recorder.activity.event(at, event, now));
    }

    /// The agents that are left alone because they kept failing to start.
    pub(crate) fn left_alone(&self) -> Vec<LeftAlone> {
        lock(&self.inner.recorder).activity.left_alone(now_ms())
    }

    /// What each chat that is busy does, by its address.
    pub(crate) fn open_turns(&self) -> HashMap<String, OpenTurn> {
        lock(&self.inner.recorder).activity.open_turns()
    }

    // ── Saving ─────────────────────────────────────────────────────────

    /// How long to wait before saving is tried again. `None` when it works.
    fn pause(&self) -> Option<Instant> {
        let failures = lock(&self.inner.health).failures;
        (failures > 0).then(|| Instant::now() + pause_after(failures, uuid::Uuid::new_v4()))
    }

    /// Save everything that waits, now. Labby calls this before it stops.
    pub async fn flush(&self) {
        self.save().await;
    }

    /// Save what waits. It goes on when the caller gives up, so that the open
    /// store and what the last run left are never lost halfway.
    async fn save(&self) {
        let usage = self.clone();
        if let Err(error) = tokio::spawn(async move { usage.save_all().await }).await {
            tracing::error!(surface = "agent_host", %error, "the task that saves token use failed");
        }
    }

    async fn save_all(&self) {
        let mut saver = self.inner.saving.lock().await;
        self.find_pools().await;
        let (batch, live) = {
            let recorder = lock(&self.inner.recorder);
            (recorder.batch(), recorder.live())
        };
        let first = !saver.begun;
        if !first && saver.connection.is_some() && batch.is_empty() {
            return;
        }
        let work = std::mem::take(&mut *saver);
        let (database, machine) = (self.inner.database.clone(), self.inner.machine.clone());
        let batch = Arc::new(batch);
        let saved = tokio::task::spawn_blocking({
            let batch = Arc::clone(&batch);
            move || {
                let mut work = work;
                let outcome = write(&mut work, &database, &machine, &batch, &live);
                if outcome.is_err() {
                    // Opened anew next time, in case the file was replaced.
                    work.connection = None;
                }
                (work, outcome)
            }
        })
        .await;
        let outcome = match saved {
            Ok((work, outcome)) => {
                *saver = work;
                outcome
            }
            // The rows of the last run went with it, but they are in the file
            // set aside, which only a save that worked deletes.
            Err(error) => {
                saver.left_behind = self.read_aside().await;
                Err(std::io::Error::other(format!("the saving task failed: {error}")).into())
            }
        };
        {
            let mut recorder = lock(&self.inner.recorder);
            recorder.load_costs(std::mem::take(&mut saver.costs));
            recorder.load_prices(&std::mem::take(&mut saver.priced));
        }
        match outcome {
            Ok(()) => {
                let waits = {
                    let mut recorder = lock(&self.inner.recorder);
                    recorder.saved(&batch);
                    !recorder.batch_is_empty()
                };
                if waits {
                    self.inner.changed.notify_one();
                }
                self.worked(batch.rows.len()).await;
            }
            Err(error) => {
                self.failed(&error);
                self.set_aside(&saver.left_behind).await;
            }
        }
    }

    async fn worked(&self, rows: usize) {
        let (since, is_aside) = {
            let mut health = lock(&self.inner.health);
            let since = health.failing_since.take();
            health.failures = 0;
            health.message = None;
            health.aside_failed = false;
            (since, std::mem::take(&mut health.is_aside))
        };
        if let Some(since) = since {
            tracing::info!(
                surface = "agent_host",
                rows,
                failing_since = %since,
                "token use is saved again, with everything that waited"
            );
        }
        if is_aside
            && let Err(error) = tokio::fs::remove_file(&self.inner.aside).await
            && error.kind() != std::io::ErrorKind::NotFound
        {
            // Saving it again at the next start changes nothing.
            tracing::debug!(
                surface = "agent_host",
                %error,
                "the file of saved token use could not be deleted"
            );
        }
    }

    fn failed(&self, error: &AgentHostError) {
        let (why, advice) = explain(error);
        let waiting = lock(&self.inner.recorder).waiting();
        let mut health = lock(&self.inner.health);
        health.failures = health.failures.saturating_add(1);
        let message = format!("Token use could not be saved: {why}. {advice}");
        let is_new = health.message.as_ref() != Some(&message);
        health.failing_since.get_or_insert_with(Timestamp::now);
        health.message = Some(message);
        if is_new {
            tracing::warn!(
                surface = "agent_host",
                kind = error.kind(),
                %error,
                waiting,
                advice,
                "token use could not be saved; Labby keeps it and tries again, and chats go on"
            );
        } else {
            tracing::debug!(
                surface = "agent_host",
                kind = error.kind(),
                failures = health.failures,
                waiting,
                "token use still could not be saved"
            );
        }
    }

    /// Note the pool of each row that has none noted, as it is now, and whose
    /// the account is. After a failure all that are still in memory are looked
    /// up again.
    async fn find_pools(&self) {
        let rows = lock(&self.inner.recorder).without_pool();
        if rows.is_empty() {
            return;
        }
        let failed = self.look_up_pools(rows).await.err();
        let mut lookups = lock(&self.inner.lookups);
        let Some(why) = failed else {
            if std::mem::take(&mut lookups.failures) > 0 {
                tracing::info!(
                    surface = "agent_host",
                    "the pools and accounts of a person can be read again, and the token use that waited names its pool and lender"
                );
            }
            return;
        };
        lookups.failures = lookups.failures.saturating_add(1);
        if lookups.failures == 1 {
            tracing::warn!(
                surface = "agent_host",
                reason = %why,
                "the pools or accounts of a person could not be read, so their newest token use names no pool or lender for now; it is looked up again"
            );
        }
        if std::mem::replace(&mut lookups.is_due, true) {
            return;
        }
        let pause = pause_after(lookups.failures, uuid::Uuid::new_v4());
        let inner = Arc::downgrade(&self.inner);
        tokio::spawn(async move {
            tokio::time::sleep(pause).await;
            if let Some(inner) = inner.upgrade() {
                lock(&inner.lookups).is_due = false;
                inner.changed.notify_one();
            }
        });
    }

    async fn look_up_pools(
        &self,
        rows: Vec<(String, OwnerId, AccountId)>,
    ) -> std::result::Result<(), String> {
        let mut pools: HashMap<OwnerId, HashMap<AccountId, AccountId>> = HashMap::new();
        let mut homes: HashMap<AccountId, Option<String>> = HashMap::new();
        let Some(accounts) = &self.inner.accounts else {
            return Ok(());
        };
        for (id, owner, account) in rows {
            if !homes.contains_key(&account) {
                let home = home_of(accounts, &account).await?;
                homes.insert(account.clone(), home);
            }
            if !pools.contains_key(&owner) {
                let found = tokio::time::timeout(POOL_TIMEOUT, accounts.pools(&owner)).await;
                let found = found
                    .map_err(|_| "it took too long".to_owned())?
                    .map_err(|error| error.to_string())?;
                let members = found.into_iter().flat_map(|pool| {
                    let id = pool.id;
                    pool.accounts.into_iter().map(move |one| (one, id.clone()))
                });
                pools.insert(owner.clone(), members.collect());
            }
            let pool = pools.get(&owner).and_then(|pools| pools.get(&account));
            let pool = pool.map(|pool| pool.as_str().to_owned());
            let home = homes.get(&account).cloned().flatten();
            lock(&self.inner.recorder).set_pool(&id, pool, home);
        }
        Ok(())
    }

    // ── The file for what could not be saved ───────────────────────────

    async fn set_aside(&self, left_behind: &Batch) {
        let mut batch = lock(&self.inner.recorder).batch();
        batch.rows.splice(0..0, left_behind.rows.iter().cloned());
        batch.lost.extend(left_behind.lost.iter().cloned());
        let earlier = &left_behind.activity;
        batch
            .activity
            .turns
            .splice(0..0, earlier.turns.iter().cloned());
        batch
            .activity
            .events
            .splice(0..0, earlier.events.iter().cloned());
        for (session, reading) in &left_behind.costs {
            batch
                .costs
                .entry(session.clone())
                .or_insert_with(|| reading.clone());
        }
        if batch.is_empty() {
            return;
        }
        let path = self.inner.aside.clone();
        let written = tokio::task::spawn_blocking(move || write_aside(&path, &batch)).await;
        let written = written.unwrap_or_else(|error| Err(std::io::Error::other(error).into()));
        let mut health = lock(&self.inner.health);
        match written {
            Ok(()) => {
                health.is_aside = true;
                health.aside_failed = false;
            }
            Err(error) => {
                if !std::mem::replace(&mut health.aside_failed, true) {
                    tracing::warn!(
                        surface = "agent_host",
                        %error,
                        "unsaved token use could not be set aside either, so it is lost if Labby stops now"
                    );
                }
            }
        }
    }

    /// What was set aside and never saved.
    async fn read_aside(&self) -> Batch {
        let path = self.inner.aside.clone();
        let read = tokio::task::spawn_blocking(move || read_aside(&path)).await;
        match read.unwrap_or_else(|error| Err(std::io::Error::other(error).into())) {
            Ok(None) => Batch::default(),
            Ok(Some(batch)) => {
                lock(&self.inner.health).is_aside = true;
                batch
            }
            Err(error) => {
                tracing::error!(
                    surface = "agent_host",
                    %error,
                    "token use that an earlier run set aside cannot be read, so it is missing from the totals; the file is kept as usage-waiting.json.unreadable"
                );
                let kept = self.inner.aside.with_extension("json.unreadable");
                drop(tokio::fs::rename(&self.inner.aside, kept).await);
                Batch::default()
            }
        }
    }

    // ── Reading ────────────────────────────────────────────────────────

    /// What was used in a time span. It includes what waits to be saved.
    pub async fn report(&self, query: Query) -> Result<Report> {
        let waiting = {
            let saver = self.inner.saving.lock().await;
            let mut waiting = lock(&self.inner.recorder).batch();
            waiting.rows.extend(saver.left_behind.rows.iter().cloned());
            waiting.lost.extend(saver.left_behind.lost.iter().cloned());
            waiting
        };
        let recording = self.recording();
        let database = self.inner.database.clone();
        let reported =
            tokio::task::spawn_blocking(move || build(&database, &query, waiting, recording))
                .await
                .map_err(|error| {
                    std::io::Error::other(format!("the reading task failed: {error}"))
                })?;
        reported.map_err(|error| match error {
            invalid @ AgentHostError::InvalidRequest(_) => invalid,
            error => {
                let (why, advice) = explain(&error);
                tracing::warn!(
                    surface = "agent_host",
                    kind = error.kind(),
                    %error,
                    "token use could not be read"
                );
                // Why saving fails says more, when that is it.
                let known = lock(&self.inner.health).message.clone();
                AgentHostError::Unavailable(
                    known
                        .unwrap_or_else(|| format!("Token use could not be read: {why}. {advice}")),
                )
            }
        })
    }

    /// How recording goes.
    #[must_use]
    pub fn recording(&self) -> Recording {
        let waiting = lock(&self.inner.recorder).waiting();
        let health = lock(&self.inner.health);
        Recording {
            ok: health.failing_since.is_none(),
            waiting: if health.failing_since.is_some() {
                u64::try_from(waiting).unwrap_or(u64::MAX)
            } else {
                0
            },
            failing_since: health.failing_since,
            message: health.message.clone(),
        }
    }

    /// What the turns of one of `owner`'s chats on this machine used, the
    /// newest `limit` of them, oldest first. An agent that reads a chat out
    /// again after a restart leaves this out and gives its turns new ids, so
    /// match them by `message`.
    pub async fn turns_of(
        &self,
        owner: &OwnerId,
        session: &SessionId,
        limit: usize,
    ) -> Result<Vec<UsageRow>> {
        let (owner, session) = (owner.clone(), session.as_str().to_owned());
        let machine = self.inner.machine.clone();
        self.with_store(move |connection| {
            store::of_session(connection, &machine, &owner, &session, limit)
        })
        .await
    }

    /// How turns went in a time span: how they ended and why, how long they
    /// took, what tools they called, and what happened to agents. While saving
    /// fails, what waits is not in it, and [`Self::recording`] says so.
    pub async fn activity(&self, query: ActivityQuery) -> Result<ActivityReport> {
        self.read_activity(move |connection| activity::report::build(connection, &query))
            .await
    }

    /// What each session did in a time span, by its id. One without a turn in
    /// it is not there.
    pub async fn session_activity(
        &self,
        query: ActivityQuery,
    ) -> Result<HashMap<String, SessionActivity>> {
        self.read_activity(move |connection| activity::report::sessions(connection, &query))
            .await
    }

    /// The ids of sessions with a turn on record that only run a further chat
    /// of another session, whose activity theirs is.
    pub async fn further_sessions(&self) -> Result<HashSet<String>> {
        self.read_activity(activity::store::further).await
    }

    /// The newest turns of one session of `owner`, or of anyone when that is
    /// `None`, and what happened to its agent.
    pub async fn activity_of(
        &self,
        owner: Option<OwnerId>,
        session: &SessionId,
    ) -> Result<SessionReport> {
        let (machine, session) = (self.inner.machine.clone(), session.as_str().to_owned());
        self.read_activity(move |connection| {
            activity::report::session(connection, &machine, owner.as_ref(), &session)
        })
        .await
    }

    async fn read_activity<T: Send + 'static>(
        &self,
        read: impl FnOnce(&Connection) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        // While saving fails it has its own pauses.
        if lock(&self.inner.health).failures == 0 {
            self.save().await;
        }
        let database = self.inner.database.clone();
        let outcome =
            tokio::task::spawn_blocking(move || read(&store::open_to_read(&database)?)).await;
        let outcome = outcome.unwrap_or_else(|error| {
            Err(std::io::Error::other(format!("the reading task failed: {error}")).into())
        });
        outcome.map_err(|error| self.unread(error))
    }

    /// Say why a report could not be made.
    fn unread(&self, error: AgentHostError) -> AgentHostError {
        if matches!(error, AgentHostError::InvalidRequest(_)) {
            return error;
        }
        let (why, advice) = explain(&error);
        tracing::warn!(
            surface = "agent_host",
            kind = error.kind(),
            %error,
            "the record of sessions could not be read"
        );
        // Why saving fails says more, when that is it.
        let known = lock(&self.inner.health).message.clone();
        AgentHostError::Unavailable(known.unwrap_or_else(|| {
            format!("The record of sessions could not be read: {why}. {advice}")
        }))
    }

    // ── Copies between linked Labbys ───────────────────────────────────

    /// What this machine recorded of `owner` since `cursor`, 0 for all of it.
    /// Rows other machines sent here are never in it.
    pub async fn rows_since(
        &self,
        owner: &OwnerId,
        cursor: i64,
        limit: usize,
    ) -> Result<UsageBatch> {
        let (owner, machine) = (owner.clone(), self.inner.machine.clone());
        let limit = limit.min(MAX_COPIED);
        let (rows, cursor) = self
            .with_store(move |connection| {
                store::rows_since(connection, &machine, &owner, cursor, limit)
            })
            .await?;
        Ok(UsageBatch { rows, cursor })
    }

    /// The next rows of `owner` that the Labby `to` has not got yet, by what
    /// [`Self::copied`] noted.
    pub async fn not_copied(&self, to: &str, owner: &OwnerId, limit: usize) -> Result<UsageBatch> {
        let key = (to.to_owned(), owner.clone());
        let cursor = self
            .with_store(move |connection| store::copied_until(connection, &key.0, &key.1))
            .await?;
        let mut batch = self.rows_since(owner, cursor, limit).await?;
        // When the lookup failed as a turn was recorded, it is not known yet
        // that its account is borrowed.
        let mut homes: HashMap<AccountId, Option<String>> = HashMap::new();
        for row in &mut batch.rows {
            let (Some(accounts), Some(account), None) =
                (&self.inner.accounts, &row.account, &row.account_home)
            else {
                continue;
            };
            let account = AccountId::new(account.clone());
            if !homes.contains_key(&account) {
                let home = home_of(accounts, &account).await.map_err(|why| {
                    AgentHostError::Unavailable(format!(
                        "it could not be read whose account a turn ran on: {why}"
                    ))
                })?;
                homes.insert(account.clone(), home);
            }
            row.account_home = homes.get(&account).cloned().flatten();
        }
        Ok(batch)
    }

    /// Note that `to` has `owner`'s rows up to `cursor`. It lasts: what was
    /// copied before a restart is not sent again, and what was not still is.
    pub async fn copied(&self, to: &str, owner: &OwnerId, cursor: i64) -> Result<()> {
        let (to, owner) = (to.to_owned(), owner.clone());
        self.with_store(move |connection| store::set_copied(connection, &to, &owner, cursor))
            .await
    }

    /// Keep rows that the linked Labby `from` recorded of `owner`, both as the
    /// link's sign-in names them and never as the rows do. `lent` are the
    /// accounts of this machine that `owner` may use there. All rows are saved
    /// or none. Returns how many were new.
    pub async fn save_copies(
        &self,
        from: &str,
        owner: &OwnerId,
        lent: &HashSet<AccountId>,
        mut rows: Vec<UsageRow>,
    ) -> Result<usize> {
        let refuse = |why: String| Err(AgentHostError::InvalidRequest(why));
        if from == self.inner.machine {
            return refuse("a Labby cannot send its own token use to itself".into());
        }
        if rows.len() > MAX_COPIED {
            return refuse(format!("send at most {MAX_COPIED} usage rows at a time"));
        }
        for row in &rows {
            row.check()?;
            if row.machine != from || row.owner != owner.as_str() {
                return refuse(
                    "a usage row names another machine or person than the one who sent it, so none of these rows were saved".into(),
                );
            }
            let is_lent = || {
                let account = row.account.as_deref().map(AccountId::new);
                account.is_some_and(|account| lent.contains(&account))
            };
            if row.account_home.as_deref() == Some(&self.inner.machine) && !is_lent() {
                return refuse(
                    "a usage row names an account of this Labby that was not lent to its sender, so none of these rows were saved".into(),
                );
            }
        }
        let now = now_ms();
        let ahead = rows.iter_mut().map(|row| row.not_after(now)).max();
        if let Some(ahead) = ahead.filter(|ahead| *ahead > CLOCK_SKEW_MS) {
            tracing::warn!(
                surface = "agent_host",
                machine = from,
                ahead_minutes = ahead / 60_000,
                "a linked Labby sent token use from the future, so it counts as used now; check both machines' clocks"
            );
        }
        self.with_store(move |connection| store::save_copies(connection, &rows))
            .await
    }

    /// Run `work` on the open store, which stays open when the caller gives up.
    async fn with_store<T: Send + 'static>(
        &self,
        work: impl FnOnce(&mut Connection) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        let mut saver = Arc::clone(&self.inner.saving).lock_owned().await;
        if saver.connection.is_none() {
            let message = lock(&self.inner.health).message.clone();
            return Err(AgentHostError::Unavailable(message.unwrap_or_else(|| {
                "Token use is not being saved yet. Try again in a moment".to_owned()
            })));
        }
        tokio::task::spawn_blocking(move || match &mut saver.connection {
            Some(connection) => work(connection),
            None => Err(AgentHostError::Unavailable(
                "Token use is not being saved yet. Try again in a moment".to_owned(),
            )),
        })
        .await
        .map_err(|error| std::io::Error::other(format!("the usage task failed: {error}")))?
    }
}

/// The Labby that lent `account` to this one, if one did.
async fn home_of(
    accounts: &Accounts,
    account: &AccountId,
) -> std::result::Result<Option<String>, String> {
    tokio::time::timeout(POOL_TIMEOUT, accounts.home_of(account))
        .await
        .map_err(|_| "it took too long".to_owned())?
        .map_err(|error| error.to_string())
}

/// The pause after `failures` failed saves: twice the last one, and a little
/// more or less, so that Labbys that share a disk do not all try at once.
fn pause_after(failures: u32, random: uuid::Uuid) -> Duration {
    let pause = FIRST_PAUSE
        .saturating_mul(1 << (failures.saturating_sub(1)).min(10))
        .min(LONGEST_PAUSE);
    let part = f64::from(random.as_bytes()[0]) / 255.0;
    pause.mul_f64(0.8 + 0.4 * part)
}

fn write(
    saver: &mut Saver,
    database: &Path,
    machine: &str,
    batch: &Batch,
    live: &HashSet<String>,
) -> Result<()> {
    let connection = match &mut saver.connection {
        Some(connection) => connection,
        none => none.insert(store::open(database)?),
    };
    if !saver.begun {
        saver.costs = store::begin(connection, machine, &saver.left_behind, live)?;
        saver.priced = store::priced(connection)?;
        if !saver.left_behind.is_empty() {
            tracing::info!(
                surface = "agent_host",
                rows = saver.left_behind.rows.len(),
                "token use that an earlier run could not save is saved now"
            );
        }
        saver.begun = true;
        saver.left_behind = Batch::default();
    }
    store::save(connection, batch)?;
    let now = now_ms();
    if now >= saver.prune_at {
        // More of them wait for the next save, so that this one is short.
        // What is saved stays saved when this fails.
        let more = activity::store::prune(connection, now - activity::store::KEEP_MS);
        saver.prune_at = match more {
            Ok(true) => now,
            Ok(false) => now + activity::store::PRUNE_EVERY_MS,
            Err(error) => {
                tracing::warn!(
                    surface = "agent_host",
                    kind = error.kind(),
                    %error,
                    "old records of sessions could not be deleted; Labby tries again in an hour"
                );
                now + activity::store::PRUNE_EVERY_MS
            }
        };
    }
    Ok(())
}

fn build(database: &Path, query: &Query, waiting: Batch, recording: Recording) -> Result<Report> {
    let mut builder = report::Builder::new(query)?;
    let connection = store::open_to_read(database)?;
    let owner = query.owner.as_ref();
    let (since, until) = (query.since.as_millisecond(), query.until.as_millisecond());
    // Newer than what is saved of the same turns.
    let ids: HashSet<_> = waiting.rows.iter().map(|row| row.id.clone()).collect();
    let (first, mut lost) = store::extent(&connection, owner, since, until)?;
    store::read(&connection, owner, since, until, |row| {
        if !ids.contains(&row.id) {
            builder.add(&row);
        }
    })?;
    let is_theirs = |theirs: &str| owner.is_none_or(|owner| owner.as_str() == theirs);
    let mut first = first;
    for row in &waiting.rows {
        builder.add(row);
        if is_theirs(&row.owner) && row.state != TurnState::Void {
            first = Some(first.map_or(row.started_ms, |first| first.min(row.started_ms)));
        }
    }
    for gone in &waiting.lost {
        if is_theirs(&gone.owner) && (since..until).contains(&gone.at_ms) {
            // It can have been saved since `waiting` was taken.
            let turns = lost.entry(gone.id.clone()).or_default();
            *turns = gone.turns.max(*turns);
        }
    }
    let lost = lost.into_values().fold(0, i64::saturating_add);
    Ok(builder.finish(first, lost, recording))
}

fn write_aside(path: &Path, batch: &Batch) -> Result<()> {
    use std::io::Write as _;
    let folder = path.parent().unwrap_or_else(|| Path::new("."));
    // Made readable by its owner only.
    let mut file = tempfile::NamedTempFile::new_in(folder)?;
    file.write_all(&serde_json::to_vec(batch)?)?;
    file.as_file().sync_all()?;
    file.persist(path).map_err(|error| error.error)?;
    Ok(())
}

fn read_aside(path: &Path) -> Result<Option<Batch>> {
    let size = match std::fs::symlink_metadata(path) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        found => found?,
    };
    if !size.is_file() || size.len() > MAX_ASIDE_BYTES {
        return Err(AgentHostError::Conflict(
            "it is no file, or too large for one Labby wrote".to_owned(),
        ));
    }
    Ok(Some(serde_json::from_slice(&std::fs::read(path)?)?))
}

/// Why the store failed, and what to do about it, for a person.
fn explain(error: &AgentHostError) -> (String, &'static str) {
    use rusqlite::ErrorCode;
    const BY_ITSELF: &str = "Labby tries again by itself, and chats go on";
    const DAMAGED: &str = "Stop Labby, move the files in agent-host whose names begin with \
         usage.sqlite3 to another folder and start Labby again; the totals then start over, and chats are not affected";
    let is_full = |io: &std::io::Error| io.kind() == std::io::ErrorKind::StorageFull;
    const NO_ROOM: &str = "Free some space; Labby then saves what waits by itself";
    const NOT_ALLOWED: &str = "Check that Labby's user owns the agent-host folder and may write in it; Labby then goes on by itself";
    match error {
        AgentHostError::Store(error) => match error.sqlite_error_code() {
            Some(ErrorCode::DiskFull) => ("the disk is full".into(), NO_ROOM),
            Some(ErrorCode::DatabaseCorrupt | ErrorCode::NotADatabase) => {
                ("the file usage.sqlite3 is damaged".into(), DAMAGED)
            }
            Some(ErrorCode::ReadOnly | ErrorCode::PermissionDenied | ErrorCode::CannotOpen) => (
                "Labby may not open or change the file usage.sqlite3".into(),
                NOT_ALLOWED,
            ),
            Some(ErrorCode::DatabaseBusy | ErrorCode::DatabaseLocked) => (
                "another program holds the file usage.sqlite3".into(),
                BY_ITSELF,
            ),
            _ => ("the file usage.sqlite3 gave an error".into(), BY_ITSELF),
        },
        AgentHostError::Io(error) if is_full(error) => ("the disk is full".into(), NO_ROOM),
        AgentHostError::Io(error) if error.kind() == std::io::ErrorKind::PermissionDenied => (
            "Labby may not write in the agent-host folder".into(),
            NOT_ALLOWED,
        ),
        AgentHostError::Conflict(why) => (
            format!("the file usage.sqlite3 does not fit: {why}"),
            "Update Labby to the version that wrote it",
        ),
        _ => ("the file usage.sqlite3 gave an error".into(), BY_ITSELF),
    }
}

#[cfg(test)]
mod tests;

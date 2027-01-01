//! SQLite store of kept runs. One thread owns the connection and commits
//! whatever waits for it together, so writes keep their order and parallel
//! calls share one disk flush.

use std::fs::File;
use std::path::{Path, PathBuf};
use std::sync::{Arc, mpsc};
use std::time::Duration;

use labby_codemode::recorder::{CallEnd, StartedCall};
use labby_runtime::error::ToolError;
use rusqlite::{Connection, OptionalExtension as _, params};
use serde_json::Value;
use sha2::{Digest as _, Sha256};
use tokio::sync::oneshot;

use super::recorder::{RunOutcome, RunRecorder, store_error};

/// Schema this build writes; a file with a newer one is left alone.
pub const SCHEMA_VERSION: i64 = 1;
const BUSY_TIMEOUT: Duration = Duration::from_secs(5);
/// Longest a read waits behind writes.
const READ_WAIT: Duration = Duration::from_secs(10);
/// Most jobs that share one commit.
const MAX_BATCH: usize = 256;
/// Largest final result kept. Far above the response budget of a run.
const MAX_OUTCOME_BYTES: usize = 2 * 1024 * 1024;
/// How long the record of an interrupted run is kept. Its caller may only ask
/// the next morning.
const INTERRUPTED_FOR: Duration = Duration::from_hours(24);

const SCHEMA: &str = "\
CREATE TABLE IF NOT EXISTS runs (
    run_id TEXT PRIMARY KEY,
    owner TEXT NOT NULL,
    instance TEXT NOT NULL,
    state TEXT NOT NULL,
    execution_id TEXT,
    read_only INTEGER NOT NULL,
    created_ms INTEGER NOT NULL,
    updated_ms INTEGER NOT NULL,
    ttl_ms INTEGER NOT NULL,
    expires_ms INTEGER,
    outcome TEXT
);
CREATE INDEX IF NOT EXISTS runs_expire ON runs(expires_ms);
CREATE TABLE IF NOT EXISTS handles (
    handle_hash TEXT PRIMARY KEY,
    run_id TEXT NOT NULL REFERENCES runs(run_id) ON DELETE CASCADE
);
CREATE INDEX IF NOT EXISTS handles_run ON handles(run_id);
CREATE TABLE IF NOT EXISTS calls (
    run_id TEXT NOT NULL REFERENCES runs(run_id) ON DELETE CASCADE,
    seq INTEGER NOT NULL,
    tool TEXT NOT NULL,
    params TEXT,
    read_only INTEGER NOT NULL,
    state TEXT NOT NULL,
    error_kind TEXT,
    result TEXT,
    artifact TEXT,
    task_upstream TEXT,
    task_id TEXT,
    PRIMARY KEY (run_id, seq)
);";

/// Resolves when the write is on disk.
pub(super) type Written = oneshot::Receiver<Result<(), ToolError>>;
/// Given the connection inside a transaction, or why there is none. The answer
/// goes out only after the commit, whose failure it is told of.
type Job = Box<dyn FnOnce(Result<&Connection, &str>) -> Answer + Send>;
type Answer = Box<dyn FnOnce(Result<(), &str>)>;

/// One change to a run's calls.
#[derive(Debug, Clone)]
pub(super) enum CallChange {
    Started(StartedCall),
    Waits {
        seq: u64,
        waits: bool,
    },
    BecameTask {
        seq: u64,
        upstream: String,
        task_id: String,
    },
    Ended {
        seq: u64,
        end: CallEnd,
    },
}

/// A run that goes on disk, with what it did so far.
pub(super) struct NewRun {
    pub(super) owner: String,
    pub(super) execution_id: Option<String>,
    pub(super) read_only: bool,
    pub(super) calls: Vec<CallChange>,
}

/// What became of a kept run.
#[derive(Debug, Clone, PartialEq)]
pub enum StoredRunState {
    /// It still goes on, here or in another live Labby process.
    Working {
        /// Whether that process is another one.
        elsewhere: bool,
    },
    /// The MCP result; `None` when it was too large to keep.
    Finished(Option<Value>),
    /// The JSON-RPC error.
    Failed(Value),
    /// Its caller cancelled it.
    Cancelled,
    /// Its process went away first.
    Interrupted,
}

/// How far a call got.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StoredCallState {
    /// Sent, with no answer seen.
    Started,
    /// A person was asked and had not answered.
    Waiting,
    /// The tool answered.
    Ok,
    /// It failed and is known to have changed nothing.
    Refused,
    /// The tool answered that it failed, maybe halfway.
    Failed,
    /// It failed in a way that leaves open whether it took effect.
    Uncertain,
}

impl StoredCallState {
    /// The state a call that ended so is in.
    #[must_use]
    pub const fn of(end: &CallEnd) -> Self {
        match end {
            CallEnd::Ok { .. } => Self::Ok,
            CallEnd::Failed {
                no_effects: true, ..
            } => Self::Refused,
            CallEnd::Failed { answered: true, .. } => Self::Failed,
            CallEnd::Failed { .. } => Self::Uncertain,
        }
    }

    const fn as_str(self) -> &'static str {
        match self {
            Self::Started => "started",
            Self::Waiting => "waiting",
            Self::Ok => "ok",
            Self::Refused => "refused",
            Self::Failed => "failed",
            Self::Uncertain => "uncertain",
        }
    }

    fn parse(text: &str) -> Self {
        match text {
            "waiting" => Self::Waiting,
            "ok" => Self::Ok,
            "refused" => Self::Refused,
            "failed" => Self::Failed,
            "started" => Self::Started,
            _ => Self::Uncertain,
        }
    }
}

/// One call of a kept run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredCall {
    /// Position among the run's calls.
    pub seq: u64,
    /// `<namespace>::<tool>`.
    pub tool: String,
    /// Redacted arguments as JSON text.
    pub params: Option<String>,
    /// Whether the tool is marked as one that only reads.
    pub read_only: bool,
    /// How far it got.
    pub state: StoredCallState,
    /// Stable kind of the error it ended with.
    pub error_kind: Option<String>,
    /// Redacted answer as JSON text, when small.
    pub result: Option<String>,
    /// Artifact that holds the whole answer.
    pub artifact: Option<String>,
    /// The connected server that took the call as a task, and the task's id.
    pub task: Option<(String, String)>,
}

/// A kept run.
#[derive(Debug, Clone, PartialEq)]
pub struct StoredRun {
    /// Identity in the store.
    pub run_id: String,
    /// What became of it.
    pub state: StoredRunState,
    /// Execution id, as in the run's own result.
    pub execution_id: Option<String>,
    /// Whether the run was confined to tools that only read.
    pub read_only: bool,
    /// When it got its first handle, in Unix milliseconds.
    pub created_ms: i64,
    /// Last change, in Unix milliseconds.
    pub updated_ms: i64,
    /// When the record goes away, in Unix milliseconds.
    pub expires_ms: Option<i64>,
    /// Its calls in the order they were made.
    pub calls: Vec<StoredCall>,
}

/// Kept runs of this Labby home.
pub struct RunStore {
    jobs: mpsc::Sender<Job>,
    path: PathBuf,
    instance: String,
    /// Locked while this process lives; another process reads that as "alive".
    #[cfg_attr(not(test), expect(dead_code, reason = "held for its lock"))]
    alive: File,
}

impl std::fmt::Debug for RunStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RunStore")
            .field("path", &self.path)
            .finish_non_exhaustive()
    }
}

impl RunStore {
    /// Open the store and mark the runs of processes that are gone as
    /// interrupted.
    pub async fn open(path: PathBuf) -> Result<Arc<Self>, ToolError> {
        tokio::task::spawn_blocking(move || Self::open_blocking(&path))
            .await
            .map_err(store_error)?
    }

    fn open_blocking(path: &Path) -> Result<Arc<Self>, ToolError> {
        let path = std::path::absolute(path).map_err(store_error)?;
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(store_error)?;
        }
        // One process at a time sets up the file and looks for dead ones. It
        // also keeps anyone from seeing a new "alive" file before its lock.
        let setup = lock_file(&with_suffix(&path, "lock"))?;
        setup.lock().map_err(store_error)?;
        if !path.exists() {
            // Created private; SQLite gives its side files the same mode.
            drop(lock_file(&path)?);
        }
        let conn = open_connection(&path).map_err(store_error)?;
        restrict(&path)?;
        let instance = ulid::Ulid::new().to_string();
        let alive = lock_file(&alive_path(&path, &instance))?;
        alive.try_lock().map_err(store_error)?;
        interrupt_dead_runs(&conn, &path, &instance).map_err(store_error)?;
        remove_dead_files(&path, &instance);
        prune(&conn).map_err(store_error)?;
        drop(setup);

        let (jobs, waiting) = mpsc::channel();
        std::thread::Builder::new()
            .name("code-mode-runs".to_owned())
            .spawn(move || work(&conn, &waiting))
            .map_err(store_error)?;
        Ok(Arc::new(Self {
            jobs,
            path,
            instance,
            alive,
        }))
    }

    /// Recorder for a new run of `owner`.
    #[must_use]
    pub fn recorder(self: &Arc<Self>, owner: &str) -> Arc<RunRecorder> {
        Arc::new(RunRecorder::new(Arc::clone(self), owner.to_owned()))
    }

    /// Leave the store as a killed process does.
    #[cfg(test)]
    pub(super) fn die(&self) {
        self.alive.unlock().unwrap();
    }

    fn submit<T: Send + 'static>(
        &self,
        op: impl FnOnce(&Connection) -> rusqlite::Result<T> + Send + 'static,
    ) -> oneshot::Receiver<Result<T, ToolError>> {
        let (reply, answer) = oneshot::channel();
        let job: Job = Box::new(move |conn| {
            let result = match conn {
                Ok(conn) => in_savepoint(conn, op).map_err(store_error),
                Err(error) => Err(store_error(error)),
            };
            Box::new(move |committed| {
                let result = match committed {
                    Ok(()) => result,
                    Err(error) => result.and_then(|_| Err(store_error(error))),
                };
                drop(reply.send(result));
            })
        });
        // A stopped thread drops the job, which the caller sees as no answer.
        drop(self.jobs.send(job));
        answer
    }

    pub(super) fn keep(
        &self,
        run_id: &str,
        new: Option<NewRun>,
        handle: &str,
        binding: &str,
        ttl: Duration,
    ) -> Written {
        let run_id = run_id.to_owned();
        let instance = self.instance.clone();
        let handle = handle_hash(handle, binding);
        self.submit(move |conn| {
            let now = now_ms();
            if let Some(new) = new {
                prune(conn)?;
                conn.prepare_cached(
                    "INSERT INTO runs (run_id, owner, instance, state, execution_id, read_only, \
                     created_ms, updated_ms, ttl_ms) VALUES (?1,?2,?3,'working',?4,?5,?6,?6,?7)",
                )?
                .execute(params![
                    run_id,
                    new.owner,
                    instance,
                    new.execution_id,
                    new.read_only,
                    now,
                    millis(ttl),
                ])?;
                for change in new.calls {
                    apply(conn, &run_id, change)?;
                }
            }
            conn.prepare_cached(
                "INSERT OR IGNORE INTO handles (handle_hash, run_id) VALUES (?1,?2)",
            )?
            .execute(params![handle, run_id])?;
            Ok(())
        })
    }

    pub(super) fn change(&self, run_id: &str, change: CallChange) -> Written {
        let run_id = run_id.to_owned();
        self.submit(move |conn| {
            let kept = conn
                .prepare_cached("UPDATE runs SET updated_ms = ?2 WHERE run_id = ?1")?
                .execute(params![run_id, now_ms()])?;
            // A run that could not be kept has no report to mislead anyone.
            if kept == 0 {
                return Ok(());
            }
            apply(conn, &run_id, change)
        })
    }

    pub(super) fn describe(&self, run_id: &str, execution_id: String, read_only: bool) -> Written {
        let run_id = run_id.to_owned();
        self.submit(move |conn| {
            conn.execute(
                "UPDATE runs SET execution_id = ?2, read_only = ?3 WHERE run_id = ?1",
                params![run_id, execution_id, read_only],
            )?;
            Ok(())
        })
    }

    pub(super) fn finish(&self, run_id: &str, outcome: RunOutcome) -> Written {
        let run_id = run_id.to_owned();
        let (state, outcome) = match outcome {
            RunOutcome::Result(value) => ("finished", Some(value.to_string())),
            RunOutcome::Error(value) => ("failed", Some(value.to_string())),
            RunOutcome::Cancelled => ("cancelled", None),
        };
        let outcome = outcome.filter(|text| text.len() <= MAX_OUTCOME_BYTES);
        self.submit(move |conn| {
            conn.execute(
                "UPDATE runs SET state = ?2, outcome = ?3, updated_ms = ?4, \
                 expires_ms = MAX(created_ms + 2 * ttl_ms, ?4 + ttl_ms) \
                 WHERE run_id = ?1 AND state IN ('working', 'interrupted')",
                params![run_id, state, outcome, now_ms()],
            )?;
            // The result says what the calls did.
            conn.execute("DELETE FROM calls WHERE run_id = ?1", [run_id])?;
            Ok(())
        })
    }

    pub(super) fn interrupt(&self, run_id: &str) -> Written {
        let run_id = run_id.to_owned();
        self.submit(move |conn| {
            conn.execute(
                "UPDATE runs SET state = 'interrupted', expires_ms = ?2 \
                 WHERE run_id = ?1 AND state = 'working'",
                params![run_id, now_ms() + millis(INTERRUPTED_FOR)],
            )?;
            Ok(())
        })
    }

    /// The run behind `handle`, if `owner` started it and presents the same
    /// `binding`.
    pub async fn find(
        &self,
        handle: &str,
        binding: &str,
        owner: &str,
    ) -> Result<Option<StoredRun>, ToolError> {
        let handle = handle_hash(handle, binding);
        let owner = owner.to_owned();
        let instance = self.instance.clone();
        let path = self.path.clone();
        let found = self.submit(move |conn| {
            let run_id = conn
                .query_row(
                    "SELECT run_id, instance, state FROM runs \
                     WHERE run_id = (SELECT run_id FROM handles WHERE handle_hash = ?1) \
                     AND owner = ?2 AND (expires_ms IS NULL OR expires_ms > ?3)",
                    params![handle, owner, now_ms()],
                    |row| Ok((row.get::<_, String>(0)?, row.get(1)?, row.get(2)?)),
                )
                .optional()?;
            let Some((run_id, owning, state)) = run_id else {
                return Ok(None);
            };
            let (owning, state): (String, String) = (owning, state);
            if state == "working" && owning != instance && !is_alive(&path, &owning) {
                interrupt_instance(conn, &owning)?;
            }
            load(conn, &run_id, &instance).map(Some)
        });
        tokio::time::timeout(READ_WAIT, found)
            .await
            .map_err(store_error)?
            .map_err(store_error)?
    }

    /// Record how a call of an interrupted run ended after all, as the server
    /// that worked on it says.
    pub async fn settle_call(&self, run_id: &str, seq: u64, end: CallEnd) -> Result<(), ToolError> {
        self.change(run_id, CallChange::Ended { seq, end })
            .await
            .map_err(store_error)?
    }
}

/// How long the store may be idle before it looks for expired runs.
const PRUNE_EVERY: Duration = if cfg!(test) {
    Duration::from_millis(50)
} else {
    Duration::from_mins(10)
};

/// Commit jobs in batches until the store is dropped.
fn work(conn: &Connection, waiting: &mpsc::Receiver<Job>) {
    loop {
        let first = match waiting.recv_timeout(PRUNE_EVERY) {
            Ok(first) => first,
            // Kept answers go at their time, also when nothing else happens.
            Err(mpsc::RecvTimeoutError::Timeout) => {
                if let Err(error) = prune(conn) {
                    tracing::warn!(
                        surface = "dispatch",
                        service = "code_mode",
                        action = "codemode.record.prune",
                        kind = "internal_error",
                        error = %error,
                        "could not delete expired Code Mode runs"
                    );
                }
                continue;
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => return,
        };
        let mut batch = vec![first];
        while batch.len() < MAX_BATCH
            && let Ok(job) = waiting.try_recv()
        {
            batch.push(job);
        }
        let begun = conn
            .execute_batch("BEGIN IMMEDIATE")
            .map_err(|error| error.to_string());
        let answers: Vec<Answer> = batch
            .into_iter()
            .map(|job| match &begun {
                Ok(()) => job(Ok(conn)),
                Err(error) => job(Err(error)),
            })
            .collect();
        let committed = begun.and_then(|()| {
            conn.execute_batch("COMMIT").map_err(|error| {
                drop(conn.execute_batch("ROLLBACK"));
                error.to_string()
            })
        });
        for answer in answers {
            answer(committed.as_ref().copied().map_err(String::as_str));
        }
    }
}

/// Keep one job's failure from taking the rest of its batch with it.
fn in_savepoint<T>(
    conn: &Connection,
    op: impl FnOnce(&Connection) -> rusqlite::Result<T>,
) -> rusqlite::Result<T> {
    conn.execute_batch("SAVEPOINT job")?;
    let result = op(conn);
    if result.is_err() {
        drop(conn.execute_batch("ROLLBACK TO job"));
    }
    conn.execute_batch("RELEASE job")?;
    result
}

fn apply(conn: &Connection, run_id: &str, change: CallChange) -> rusqlite::Result<()> {
    match change {
        CallChange::Started(call) => {
            conn.prepare_cached(
                "INSERT INTO calls (run_id, seq, tool, params, read_only, state) \
                 VALUES (?1,?2,?3,?4,?5,?6) \
                 ON CONFLICT (run_id, seq) DO UPDATE \
                 SET read_only = read_only AND excluded.read_only",
            )?
            .execute(params![
                run_id,
                column(call.seq),
                call.tool,
                call.params,
                call.read_only,
                StoredCallState::Started.as_str(),
            ])?;
        }
        CallChange::Waits { seq, waits } => {
            let state = if waits {
                StoredCallState::Waiting
            } else {
                StoredCallState::Started
            };
            conn.prepare_cached("UPDATE calls SET state = ?3 WHERE run_id = ?1 AND seq = ?2")?
                .execute(params![run_id, column(seq), state.as_str()])?;
        }
        CallChange::BecameTask {
            seq,
            upstream,
            task_id,
        } => {
            conn.prepare_cached(
                "UPDATE calls SET task_upstream = ?3, task_id = ?4 WHERE run_id = ?1 AND seq = ?2",
            )?
            .execute(params![run_id, column(seq), upstream, task_id])?;
        }
        CallChange::Ended { seq, end } => {
            let state = StoredCallState::of(&end);
            let (error_kind, result, artifact) = match end {
                CallEnd::Ok { result, artifact } => (None, result, artifact),
                CallEnd::Failed { kind, .. } => (Some(kind), None, None),
            };
            conn.prepare_cached(
                "UPDATE calls SET state = ?3, error_kind = ?4, result = ?5, artifact = ?6 \
                 WHERE run_id = ?1 AND seq = ?2",
            )?
            .execute(params![
                run_id,
                column(seq),
                state.as_str(),
                error_kind,
                result,
                artifact
            ])?;
        }
    }
    Ok(())
}

fn load(conn: &Connection, run_id: &str, instance: &str) -> rusqlite::Result<StoredRun> {
    let calls = conn
        .prepare_cached(
            "SELECT seq, tool, params, read_only, state, error_kind, result, artifact, \
             task_upstream, task_id FROM calls WHERE run_id = ?1 ORDER BY seq",
        )?
        .query_map([run_id], |row| {
            Ok(StoredCall {
                seq: u64::try_from(row.get::<_, i64>(0)?).unwrap_or_default(),
                tool: row.get(1)?,
                params: row.get(2)?,
                read_only: row.get(3)?,
                state: StoredCallState::parse(&row.get::<_, String>(4)?),
                error_kind: row.get(5)?,
                result: row.get(6)?,
                artifact: row.get(7)?,
                task: row
                    .get::<_, Option<String>>(8)?
                    .zip(row.get::<_, Option<String>>(9)?),
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    conn.query_row(
        "SELECT state, instance, outcome, execution_id, read_only, created_ms, updated_ms, \
         expires_ms FROM runs WHERE run_id = ?1",
        [run_id],
        |row| {
            let outcome = row
                .get::<_, Option<String>>(2)?
                .and_then(|text| serde_json::from_str::<Value>(&text).ok());
            let state = match row.get::<_, String>(0)?.as_str() {
                "working" => StoredRunState::Working {
                    elsewhere: row.get::<_, String>(1)? != instance,
                },
                "finished" => StoredRunState::Finished(outcome),
                "failed" => StoredRunState::Failed(outcome.unwrap_or_default()),
                "cancelled" => StoredRunState::Cancelled,
                _ => StoredRunState::Interrupted,
            };
            Ok(StoredRun {
                run_id: run_id.to_owned(),
                state,
                execution_id: row.get(3)?,
                read_only: row.get(4)?,
                created_ms: row.get(5)?,
                updated_ms: row.get(6)?,
                expires_ms: row.get(7)?,
                calls,
            })
        },
    )
}

fn open_connection(path: &Path) -> Result<Connection, String> {
    let text = |error: rusqlite::Error| error.to_string();
    let conn = Connection::open(path).map_err(text)?;
    conn.busy_timeout(BUSY_TIMEOUT).map_err(text)?;
    let version: i64 = conn
        .query_row("PRAGMA user_version", [], |row| row.get(0))
        .map_err(text)?;
    if version > SCHEMA_VERSION {
        return Err(format!(
            "written by a newer Labby (schema {version}, this one knows {SCHEMA_VERSION})"
        ));
    }
    conn.pragma_update(None, "journal_mode", "WAL")
        .map_err(text)?;
    // A record that a power cut takes back would call an uncertain call one
    // that was never made.
    conn.pragma_update(None, "synchronous", "FULL")
        .map_err(text)?;
    conn.pragma_update(None, "foreign_keys", "ON")
        .map_err(text)?;
    // Results go away with their runs, not only from the index.
    conn.pragma_update(None, "secure_delete", "ON")
        .map_err(text)?;
    conn.execute_batch(SCHEMA).map_err(text)?;
    conn.pragma_update(None, "user_version", SCHEMA_VERSION)
        .map_err(text)?;
    Ok(conn)
}

/// Delete runs whose time is up. A working run has no end yet.
fn prune(conn: &Connection) -> rusqlite::Result<()> {
    conn.prepare_cached("DELETE FROM runs WHERE expires_ms <= ?1")?
        .execute([now_ms()])?;
    Ok(())
}

fn interrupt_dead_runs(conn: &Connection, path: &Path, instance: &str) -> rusqlite::Result<()> {
    let owning = conn
        .prepare("SELECT DISTINCT instance FROM runs WHERE state = 'working'")?
        .query_map([], |row| row.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for dead in owning
        .iter()
        .filter(|owning| *owning != instance && !is_alive(path, owning))
    {
        let runs = interrupt_instance(conn, dead)?;
        tracing::info!(
            surface = "dispatch",
            service = "code_mode",
            action = "codemode.record.interrupted",
            runs,
            "marked Code Mode runs of an ended Labby process as interrupted"
        );
    }
    Ok(())
}

fn interrupt_instance(conn: &Connection, instance: &str) -> rusqlite::Result<usize> {
    conn.execute(
        "UPDATE runs SET state = 'interrupted', expires_ms = ?2 \
         WHERE instance = ?1 AND state = 'working'",
        params![instance, now_ms() + millis(INTERRUPTED_FOR)],
    )
}

/// Whether the process behind `instance` still holds its lock.
fn is_alive(path: &Path, instance: &str) -> bool {
    match File::options()
        .read(true)
        .write(true)
        .open(alive_path(path, instance))
    {
        Ok(file) => file.try_lock().is_err(),
        Err(error) => error.kind() != std::io::ErrorKind::NotFound,
    }
}

/// Remove the "alive" files of processes that are gone.
fn remove_dead_files(path: &Path, instance: &str) {
    let (Some(parent), Some(name)) = (path.parent(), path.file_name()) else {
        return;
    };
    let prefix = format!("{}.alive-", name.to_string_lossy());
    for entry in std::fs::read_dir(parent).into_iter().flatten().flatten() {
        let file = entry.file_name();
        if let Some(other) = file.to_string_lossy().strip_prefix(&prefix)
            && other != instance
            && !is_alive(path, other)
        {
            drop(std::fs::remove_file(entry.path()));
        }
    }
}

fn alive_path(path: &Path, instance: &str) -> PathBuf {
    with_suffix(path, &format!("alive-{instance}"))
}

fn with_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(".");
    name.push(suffix);
    PathBuf::from(name)
}

fn lock_file(path: &Path) -> Result<File, ToolError> {
    labby_auth::util::open_restricted_lock_file(path).map_err(store_error)
}

/// Results are the caller's: only Labby's own account may read the file.
fn restrict(path: &Path) -> Result<(), ToolError> {
    for file in [
        path.to_owned(),
        PathBuf::from(format!("{}-wal", path.display())),
        PathBuf::from(format!("{}-shm", path.display())),
    ] {
        if file.exists() {
            labby_auth::util::harden_secret_file(&file).map_err(store_error)?;
        }
    }
    Ok(())
}

fn handle_hash(handle: &str, binding: &str) -> String {
    let mut hash = Sha256::new();
    hash.update(handle.as_bytes());
    hash.update([0]);
    hash.update(binding.as_bytes());
    hex::encode(hash.finalize())
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, millis)
}

fn millis(duration: Duration) -> i64 {
    i64::try_from(duration.as_millis()).unwrap_or(i64::MAX)
}

fn column(seq: u64) -> i64 {
    i64::try_from(seq).unwrap_or(i64::MAX)
}

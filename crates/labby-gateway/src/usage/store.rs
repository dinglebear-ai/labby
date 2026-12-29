//! `UsageStore`: a small connection-pooled SQLite store for gateway call
//! telemetry. Mirrors `labby-auth`'s `SqliteStore` (`crates/labby-auth/src/sqlite.rs`).
//! No at-rest encryption is needed here (the store holds no credentials), but
//! file permissions ARE restricted to owner-only: `actor` is a stable
//! per-user OAuth subject identifier, which is privacy-sensitive even though
//! it is not a secret.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use rusqlite::{Connection, params};

use labby_runtime::error::ToolError;

use super::types::UpstreamCallRecord;

const SQLITE_BUSY_TIMEOUT_MS: u64 = 5_000;
// Bounds read/write interleaving under WAL mode — SQLite still serializes
// actual writers regardless of connection count, so this does not buy write
// parallelism, only concurrent readers alongside a writer.
const SQLITE_POOL_SIZE: usize = 4;
// Bound admitted operations, including active workers and async waiters.
// Saturation returns the existing storage error instead of growing a queue.
const SQLITE_PENDING_LIMIT: usize = 64;
const SCHEMA_VERSION: i64 = 4;
/// Max rows deleted per `DELETE` statement in `prune_older_than`'s batching
/// loop, so a large prune backlog doesn't hold the writer lock in one shot.
const PRUNE_BATCH_SIZE: i64 = 5_000;
/// Caps in-flight fire-and-forget usage-write tasks (see
/// `UsageStore::record_detached`). Telemetry writes are best-effort: when
/// saturated, a write is dropped and logged rather than the caller blocking
/// or an unbounded number of tasks/connections piling up under a burst.
const WRITE_SEMAPHORE_PERMITS: usize = 64;

#[derive(Clone)]
pub struct UsageStore {
    conns: Arc<Vec<Arc<tokio::sync::Mutex<Connection>>>>,
    admission: Arc<tokio::sync::Semaphore>,
    next_conn: Arc<AtomicUsize>,
    path: Arc<PathBuf>,
    write_semaphore: Arc<tokio::sync::Semaphore>,
}

impl std::fmt::Debug for UsageStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("UsageStore")
            .field("path", &self.path)
            .finish_non_exhaustive()
    }
}

impl UsageStore {
    pub async fn open(path: PathBuf) -> Result<Self, ToolError> {
        let path_for_open = path.clone();
        let conns = tokio::task::spawn_blocking(move || {
            open_connections(path_for_open.as_path(), SQLITE_POOL_SIZE)
        })
        .await
        .map_err(|error| storage_error(format!("sqlite open task failed: {error}")))??;
        Ok(Self {
            conns: Arc::new(
                conns
                    .into_iter()
                    .map(|conn| Arc::new(tokio::sync::Mutex::new(conn)))
                    .collect(),
            ),
            admission: Arc::new(tokio::sync::Semaphore::new(SQLITE_PENDING_LIMIT)),
            next_conn: Arc::new(AtomicUsize::new(0)),
            path: Arc::new(path),
            write_semaphore: Arc::new(tokio::sync::Semaphore::new(WRITE_SEMAPHORE_PERMITS)),
        })
    }

    /// Test seam for saturating the write bound; production writes go
    /// through [`Self::record_detached`].
    #[cfg(test)]
    pub(crate) fn write_semaphore(&self) -> Arc<tokio::sync::Semaphore> {
        Arc::clone(&self.write_semaphore)
    }

    /// Wait until every fire-and-forget usage write that acquired a permit has
    /// finished. Test-only; production callers use the bounded
    /// [`Self::flush_pending_writes`].
    #[cfg(test)]
    pub(crate) async fn drain_pending_writes(&self) {
        let permits = self
            .write_semaphore
            .clone()
            .acquire_many_owned(WRITE_SEMAPHORE_PERMITS as u32)
            .await
            .expect("usage write semaphore remains open");
        drop(permits);
    }

    /// Wait, at most `timeout`, for in-flight detached writes to finish.
    /// A one-shot process calls this before it exits so the rows its last
    /// calls queued are not lost with the runtime. Returns false on timeout.
    pub async fn flush_pending_writes(&self, timeout: std::time::Duration) -> bool {
        let all =
            Arc::clone(&self.write_semaphore).acquire_many_owned(WRITE_SEMAPHORE_PERMITS as u32);
        matches!(tokio::time::timeout(timeout, all).await, Ok(Ok(_)))
    }

    /// Fire-and-forget write that never blocks or fails the caller.
    ///
    /// Acquires an owned permit *before* spawning so a saturated semaphore
    /// bounds the number of spawned tasks, not just concurrent DB writes. A
    /// saturated store drops the record with a warning: telemetry is
    /// best-effort. Must be called inside a Tokio runtime.
    pub fn record_detached(self: Arc<Self>, record: UpstreamCallRecord) {
        self.record_detached_with_drain(record, None);
    }

    pub(crate) fn record_detached_with_drain(
        self: Arc<Self>,
        record: UpstreamCallRecord,
        source: Option<Arc<dyn labby_runtime::RuntimeDrainSource>>,
    ) {
        let Ok(permit) = Arc::clone(&self.write_semaphore).try_acquire_owned() else {
            tracing::warn!(
                upstream = %record.upstream_name,
                tool = %record.tool_name,
                capability = %record.capability,
                "usage store write dropped: too many in-flight writes"
            );
            return;
        };
        let lease = source.as_ref().and_then(|source| source.enter());
        if lease.is_none()
            && let Some(source) = &source
        {
            // This record may belong to an RPC already admitted before the
            // gate closed. Preserve ordinary telemetry but invalidate any
            // previous proof before starting its unadmitted write.
            source.mark_unknown();
        }
        let work = DetachedUsageWork {
            _permit: permit,
            _lease: lease,
            source,
            committed: false,
        };
        tokio::spawn(async move {
            if let Err(error) = self.record_call_inner(record, Some(work)).await {
                tracing::warn!(error = %error, "usage store record_call failed");
            }
        });
    }

    pub async fn record_call(&self, record: UpstreamCallRecord) -> Result<(), ToolError> {
        self.record_call_inner(record, None).await
    }

    async fn record_call_inner(
        &self,
        record: UpstreamCallRecord,
        mut work: Option<DetachedUsageWork>,
    ) -> Result<(), ToolError> {
        debug_assert!(
            !record.actor.is_empty(),
            "UpstreamCallRecord.actor must not be empty — use \"unattributed\" for missing subjects"
        );
        self.with_conn(move |conn| {
            let attribution = record.attribution.unwrap_or_default();
            conn.execute(
                "INSERT INTO upstream_calls (
                    ts_unix, upstream_name, tool_name, capability, operation,
                    subject_scoped, actor, outcome, elapsed_ms, response_bytes, inbound_actor,actor_kind,surface,client_name,client_version,agent_id,task_id,harness_id,upstream_subject_tag,network_origin,authorized_client_id
                 ) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17,?18,?19,?20,?21)",
                params![
                    record.ts_unix,
                    record.upstream_name,
                    record.tool_name,
                    record.capability,
                    record.operation,
                    record.subject_scoped,
                    record.actor,
                    record.outcome,
                    record.elapsed_ms,
                    record.response_bytes,
                    attribution.inbound_actor,
                    attribution.actor_kind,
                    attribution.surface,
                    attribution.client_name,
                    attribution.client_version,
                    attribution.agent_id,
                    attribution.task_id,
                    attribution.harness_id,
                    attribution.upstream_subject_tag,
                    attribution.network_origin,
                    attribution.authorized_client_id,
                ],
            )
            .map_err(sqlite_error)?;
            if let Some(mut work) = work.take() {
                work.committed = true;
            }
            Ok(())
        })
        .await
    }

    /// Delete rows older than `cutoff_unix`. Returns the total number of
    /// deleted rows.
    ///
    /// Deletes in bounded batches (`PRUNE_BATCH_SIZE` rows per statement)
    /// rather than one unbounded `DELETE`, so a large backlog doesn't hold
    /// SQLite's single writer lock for an extended stretch. Loops until a
    /// batch deletes zero rows.
    pub async fn prune_older_than(&self, cutoff_unix: i64) -> Result<u64, ToolError> {
        self.prune_with_lease(cutoff_unix, None).await
    }

    async fn prune_with_lease(
        &self,
        cutoff_unix: i64,
        lease: Option<Arc<dyn labby_runtime::RuntimeDrainLease>>,
    ) -> Result<u64, ToolError> {
        let mut total_deleted: u64 = 0;
        loop {
            let deleted = self
                .with_prune_conn(lease.clone(), move |conn| {
                    let deleted = conn
                        .execute(
                            "DELETE FROM upstream_calls WHERE id IN (
                                SELECT id FROM upstream_calls WHERE ts_unix < ?1 LIMIT ?2
                             )",
                            params![cutoff_unix, PRUNE_BATCH_SIZE],
                        )
                        .map_err(sqlite_error)?;
                    Ok(deleted as u64)
                })
                .await?;
            total_deleted += deleted;
            if deleted == 0 {
                break;
            }
        }
        Ok(total_deleted)
    }

    /// The actual SQLite worker holds its share until the operation returns,
    /// including when the async prune waiter is cancelled.
    async fn with_prune_conn<T, F>(
        &self,
        lease: Option<Arc<dyn labby_runtime::RuntimeDrainLease>>,
        op: F,
    ) -> Result<T, ToolError>
    where
        T: Send + 'static,
        F: FnOnce(&Connection) -> Result<T, ToolError> + Send + 'static,
    {
        self.with_conn(move |conn| {
            let _worker_lease = lease;
            op(conn)
        })
        .await
    }

    async fn prune_with_admission(
        &self,
        cutoff: i64,
        drain: Option<&dyn labby_runtime::RuntimeDrainSource>,
    ) -> Option<Result<u64, ToolError>> {
        let lease = match drain {
            Some(source) => Some(source.enter()?),
            None => None,
        };
        Some(self.prune_with_lease(cutoff, lease).await)
    }

    /// Spawn a background loop that periodically prunes rows older than
    /// `retention_secs`. Ticks every `interval`; missed ticks are skipped
    /// (not backlogged) so a slow prune never causes a burst of catch-up runs.
    pub fn spawn_prune_loop(self: Arc<Self>, retention_secs: i64, interval: std::time::Duration) {
        self.spawn_prune_loop_with_drain(retention_secs, interval, None);
    }

    /// Register each admitted pruning pass with the owning runtime gate.
    /// This does not claim that any other background worker is accounted for.
    pub fn spawn_prune_loop_with_drain(
        self: Arc<Self>,
        retention_secs: i64,
        interval: std::time::Duration,
        drain: Option<Arc<dyn labby_runtime::RuntimeDrainSource>>,
    ) {
        tokio::spawn(self.run_prune_loop_owned(
            retention_secs,
            interval,
            drain,
            tokio_util::sync::CancellationToken::new(),
        ));
    }

    /// Hosted worker: cancellation only stops the next pass, never abandons
    /// an admitted SQLite worker. The caller owns the actual future/join.
    pub async fn run_prune_loop_owned(
        self: Arc<Self>,
        retention_secs: i64,
        interval: std::time::Duration,
        drain: Option<Arc<dyn labby_runtime::RuntimeDrainSource>>,
        cancel: tokio_util::sync::CancellationToken,
    ) {
        let mut ticker = tokio::time::interval(interval);
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        // Tracks consecutive prune failures so a sustained failure (disk
        // full, permissions) escalates to `error` instead of looking
        // identical to a single transient blip in the logs.
        let mut consecutive_failures: u32 = 0;
        loop {
            tokio::select! {
                biased;
                () = cancel.cancelled() => break,
                _ = ticker.tick() => {}
            }
            let now_unix = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_secs() as i64)
                .unwrap_or(0);
            let cutoff = now_unix.saturating_sub(retention_secs);
            let Some(result) = self.prune_with_admission(cutoff, drain.as_deref()).await else {
                continue;
            };
            match result {
                Ok(deleted) => {
                    consecutive_failures = 0;
                    if deleted > 0 {
                        tracing::info!(deleted, "pruned stale gateway usage records");
                    }
                }
                Err(error) => {
                    consecutive_failures += 1;
                    if consecutive_failures >= 3 {
                        tracing::error!(
                            error = %error,
                            consecutive_failures,
                            "gateway usage prune failed repeatedly"
                        );
                    } else {
                        tracing::warn!(
                            error = %error,
                            consecutive_failures,
                            "gateway usage prune failed"
                        );
                    }
                }
            }
        }
    }

    pub(crate) async fn with_conn<T, F>(&self, op: F) -> Result<T, ToolError>
    where
        T: Send + 'static,
        F: FnOnce(&Connection) -> Result<T, ToolError> + Send + 'static,
    {
        let conns = Arc::clone(&self.conns);
        let len = conns.len();
        let idx = self.next_conn.fetch_add(1, Ordering::Relaxed) % len;
        let permit = self
            .admission
            .clone()
            .try_acquire_owned()
            .map_err(|_| storage_error("sqlite store busy".to_string()))?;
        // Connection waiters park before entering the shared blocking executor.
        // The worker owns capacity and its connection until work actually ends.
        let guard = {
            // Prefer any idle connection before queueing on the round-robin
            // candidate. A busy connection must not strand idle pool capacity.
            let available = (0..len)
                .find_map(|offset| conns[(idx + offset) % len].clone().try_lock_owned().ok());
            match available {
                Some(guard) => guard,
                None => conns[idx].clone().lock_owned().await,
            }
        };
        tokio::task::spawn_blocking(move || {
            let _permit = permit;
            op(&guard)
        })
        .await
        .map_err(|error| storage_error(format!("sqlite task failed: {error}")))?
    }
}

/// Keep both actual SQLite capacity and rolling admission until the blocking
/// insert has returned. Dropped waiters cannot turn a pending write into a
/// successful local receipt.
struct DetachedUsageWork {
    _lease: Option<Arc<dyn labby_runtime::RuntimeDrainLease>>,
    _permit: tokio::sync::OwnedSemaphorePermit,
    source: Option<Arc<dyn labby_runtime::RuntimeDrainSource>>,
    committed: bool,
}

impl Drop for DetachedUsageWork {
    fn drop(&mut self) {
        if !self.committed
            && let Some(source) = &self.source
        {
            source.mark_unknown();
        }
    }
}

fn open_connections(path: &Path, count: usize) -> Result<Vec<Connection>, ToolError> {
    (0..count).map(|_| open_connection(path)).collect()
}

#[cfg(unix)]
fn prepare_usage_database_file(path: &Path) -> Result<(), ToolError> {
    use rustix::fs::{Mode, OFlags};

    let fd = rustix::fs::open(
        path,
        OFlags::RDWR | OFlags::CREATE | OFlags::CLOEXEC | OFlags::NOFOLLOW,
        Mode::from_raw_mode(0o600),
    )
    .map_err(|error| storage_error(format!("open usage database `{}`: {error}", path.display())))?;
    drop(fd);
    ensure_restrictive_permissions(path)
}

#[cfg(not(unix))]
fn prepare_usage_database_file(_path: &Path) -> Result<(), ToolError> {
    Ok(())
}

#[cfg(unix)]
fn ensure_restrictive_permissions(path: &Path) -> Result<(), ToolError> {
    use std::os::unix::fs::PermissionsExt;

    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))
        .map_err(|error| storage_error(format!("chmod 0600 `{}`: {error}", path.display())))
}

#[cfg(windows)]
fn ensure_restrictive_permissions(path: &Path) -> Result<(), ToolError> {
    labby_auth::util::harden_secret_file(path)
        .map_err(|error| storage_error(format!("harden ACL `{}`: {error}", path.display())))
}

fn open_connection(path: &Path) -> Result<Connection, ToolError> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|error| {
            storage_error(format!(
                "create usage database directory `{}`: {error}",
                parent.display()
            ))
        })?;
    }
    // SQLite ignores busy_timeout when switching into WAL mode, so concurrent
    // first opens hold this lock file until the connection is configured.
    // Relative store paths are allowed; the lock helper needs an absolute one.
    let mut lock_path = std::path::absolute(path)
        .map_err(|error| storage_error(format!("resolve usage database path: {error}")))?
        .into_os_string();
    lock_path.push(".lock");
    let init_lock = labby_auth::util::open_restricted_lock_file(Path::new(&lock_path))
        .map_err(|error| storage_error(format!("lock usage database: {error}")))?;
    init_lock
        .lock()
        .map_err(|error| storage_error(format!("lock usage database: {error}")))?;
    prepare_usage_database_file(path)?;
    let conn = Connection::open(path).map_err(sqlite_error)?;
    let version: i64 = conn
        .pragma_query_value(None, "user_version", |row| row.get(0))
        .map_err(sqlite_error)?;
    if version > SCHEMA_VERSION {
        return Err(ToolError::internal_message(
            "Usage database schema is newer than this binary",
        ));
    }
    ensure_restrictive_permissions(path)?;
    conn.busy_timeout(std::time::Duration::from_millis(SQLITE_BUSY_TIMEOUT_MS))
        .map_err(sqlite_error)?;
    conn.pragma_update(None, "journal_mode", "WAL")
        .map_err(sqlite_error)?;
    // Safe alongside WAL: reduces per-insert fsync cost. This is a write-heavy
    // best-effort telemetry table, not a durability-critical one — losing the
    // last few writes on a hard crash is an acceptable tradeoff.
    conn.pragma_update(None, "synchronous", "NORMAL")
        .map_err(sqlite_error)?;
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS upstream_calls (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            ts_unix INTEGER NOT NULL,
            upstream_name TEXT NOT NULL,
            tool_name TEXT NOT NULL,
            capability TEXT NOT NULL DEFAULT 'tools',
            operation TEXT NOT NULL DEFAULT 'tool.call',
            subject_scoped INTEGER NOT NULL DEFAULT 0,
            actor TEXT NOT NULL DEFAULT 'unattributed',
            outcome TEXT NOT NULL,
            elapsed_ms INTEGER NOT NULL,
            response_bytes INTEGER
        );
        CREATE INDEX IF NOT EXISTS idx_upstream_calls_ts ON upstream_calls(ts_unix);
        CREATE INDEX IF NOT EXISTS idx_upstream_calls_page ON upstream_calls(ts_unix DESC, id DESC);
        CREATE INDEX IF NOT EXISTS idx_upstream_calls_upstream ON upstream_calls(upstream_name, ts_unix);
        CREATE INDEX IF NOT EXISTS idx_upstream_calls_tool ON upstream_calls(upstream_name, tool_name);
        CREATE INDEX IF NOT EXISTS idx_upstream_calls_qualified_tool ON upstream_calls((upstream_name || '::' || tool_name));
        CREATE INDEX IF NOT EXISTS idx_upstream_calls_actor ON upstream_calls(actor);",
    )
    .map_err(sqlite_error)?;
    conn.execute_batch("BEGIN IMMEDIATE;")
        .map_err(sqlite_error)?;
    if let Err(error) = migrate_v2(&conn)
        .and_then(|()| migrate_v3(&conn))
        .and_then(|()| migrate_v4(&conn))
    {
        drop(conn.execute_batch("ROLLBACK;"));
        return Err(error);
    }
    conn.execute_batch(
        "CREATE INDEX IF NOT EXISTS idx_upstream_calls_capability_ts ON upstream_calls(capability, ts_unix);
         CREATE INDEX IF NOT EXISTS idx_upstream_calls_operation_ts ON upstream_calls(operation, ts_unix);
         CREATE INDEX IF NOT EXISTS idx_upstream_calls_subject_scoped_ts ON upstream_calls(subject_scoped, ts_unix);",
    )
    .map_err(sqlite_error)?;
    conn.execute_batch(&format!("PRAGMA user_version = {SCHEMA_VERSION}; COMMIT;"))
        .map_err(sqlite_error)?;
    for suffix in ["-wal", "-shm"] {
        let sidecar = PathBuf::from(format!("{}{suffix}", path.display()));
        if sidecar.exists() {
            ensure_restrictive_permissions(&sidecar)?;
        }
    }
    Ok(conn)
}

fn migrate_v2(conn: &Connection) -> Result<(), ToolError> {
    let mut statement = conn
        .prepare("PRAGMA table_info(upstream_calls)")
        .map_err(sqlite_error)?;
    let columns = statement
        .query_map([], |row| row.get::<_, String>(1))
        .map_err(sqlite_error)?
        .collect::<rusqlite::Result<std::collections::HashSet<_>>>()
        .map_err(sqlite_error)?;
    drop(statement);
    for (name, definition) in [
        ("capability", "TEXT NOT NULL DEFAULT 'tools'"),
        ("operation", "TEXT NOT NULL DEFAULT 'tool.call'"),
        ("subject_scoped", "INTEGER NOT NULL DEFAULT 0"),
        ("response_bytes", "INTEGER"),
    ] {
        if !columns.contains(name) {
            conn.execute_batch(&format!(
                "ALTER TABLE upstream_calls ADD COLUMN {name} {definition};"
            ))
            .map_err(sqlite_error)?;
        }
    }
    Ok(())
}

fn migrate_v3(conn: &Connection) -> Result<(), ToolError> {
    let mut statement = conn
        .prepare("PRAGMA table_info(upstream_calls)")
        .map_err(sqlite_error)?;
    let columns = statement
        .query_map([], |row| row.get::<_, String>(1))
        .map_err(sqlite_error)?
        .collect::<rusqlite::Result<std::collections::HashSet<_>>>()
        .map_err(sqlite_error)?;
    drop(statement);
    for name in [
        "inbound_actor",
        "actor_kind",
        "surface",
        "client_name",
        "client_version",
        "agent_id",
        "task_id",
        "harness_id",
        "upstream_subject_tag",
    ] {
        if !columns.contains(name) {
            conn.execute_batch(&format!("ALTER TABLE upstream_calls ADD COLUMN {name} TEXT CHECK({name} IS NULL OR length({name})<=512);")).map_err(sqlite_error)?;
        }
    }
    Ok(())
}
/// v4: per-call network origin and verified OAuth client, for the client
/// breakdown in `gateway.usage.metrics`.
fn migrate_v4(conn: &Connection) -> Result<(), ToolError> {
    let mut statement = conn
        .prepare("PRAGMA table_info(upstream_calls)")
        .map_err(sqlite_error)?;
    let columns = statement
        .query_map([], |row| row.get::<_, String>(1))
        .map_err(sqlite_error)?
        .collect::<rusqlite::Result<std::collections::HashSet<_>>>()
        .map_err(sqlite_error)?;
    drop(statement);
    for (name, limit) in [("network_origin", 64), ("authorized_client_id", 512)] {
        if !columns.contains(name) {
            conn.execute_batch(&format!("ALTER TABLE upstream_calls ADD COLUMN {name} TEXT CHECK({name} IS NULL OR length({name})<={limit});")).map_err(sqlite_error)?;
        }
    }
    Ok(())
}

fn read_attribution(
    row: &rusqlite::Row<'_>,
    start: usize,
) -> rusqlite::Result<Option<labby_runtime::usage_actor::UsageAttribution>> {
    read_attribution_columns(row, start, false)
}

/// `with_origin` reads `network_origin` and `authorized_client_id` from the two
/// columns after the nine base attribution columns.
fn read_attribution_columns(
    row: &rusqlite::Row<'_>,
    start: usize,
    with_origin: bool,
) -> rusqlite::Result<Option<labby_runtime::usage_actor::UsageAttribution>> {
    let value = labby_runtime::usage_actor::UsageAttribution {
        inbound_actor: row.get(start)?,
        actor_kind: row.get(start + 1)?,
        surface: row.get(start + 2)?,
        client_name: row.get(start + 3)?,
        client_version: row.get(start + 4)?,
        agent_id: row.get(start + 5)?,
        task_id: row.get(start + 6)?,
        harness_id: row.get(start + 7)?,
        upstream_subject_tag: row.get(start + 8)?,
        network_origin: if with_origin {
            row.get(start + 9)?
        } else {
            None
        },
        authorized_client_id: if with_origin {
            row.get(start + 10)?
        } else {
            None
        },
    };
    Ok((value != Default::default()).then_some(value))
}

impl UsageStore {
    pub async fn metrics(
        &self,
        query: super::query::UsageMetricsQuery,
    ) -> Result<super::query::UsageMetrics, ToolError> {
        self.metrics_in_snapshot(query, || {}).await
    }

    // The observer is a deterministic test seam for writes between aggregate
    // reads. Production supplies a zero-cost no-op; all reads still own one tx.
    async fn metrics_in_snapshot(
        &self,
        query: super::query::UsageMetricsQuery,
        after_totals: impl FnOnce() + Send + 'static,
    ) -> Result<super::query::UsageMetrics, ToolError> {
        self.with_conn(move |conn| {
            let tx = conn.unchecked_transaction().map_err(sqlite_error)?;
            let result = (|| {
            let conn = &*tx;
            let (where_clause, bind) = usage_where_clause(
                &query.since_unix, &query.until_unix, &query.upstream, &query.tool,
                &query.capability, &query.operation, &query.subject_scoped,
                &query.actor, &query.client_name, &query.client_version, &query.agent_id,
                &query.outcome, &query.search, &query.allowed_upstreams,
            );
            let (window_where_clause, window_bind) = usage_where_clause(
                &query.since_unix, &query.until_unix, &None, &None,
                &None, &None, &None, &None, &None, &None, &None, &None, &None,
                &query.allowed_upstreams,
            );
            let has_detail_filters = query.upstream.is_some()
                || query.tool.is_some()
                || query.capability.is_some()
                || query.operation.is_some()
                || query.subject_scoped.is_some()
                || query.actor.is_some()
                || query.client_name.is_some()
                || query.client_version.is_some()
                || query.agent_id.is_some()
                || query.outcome.is_some()
                || query
                    .search
                    .as_deref()
                    .is_some_and(|search| !search.trim().is_empty());

            let bounded_total = bounded_matching_count(conn, &where_clause, &bind)?;
            ensure_metrics_row_limit("usage metrics query", bounded_total)?;

            let (total_calls, error_calls, avg_elapsed_ms): (i64, i64, f64) = conn
                .query_row(
                    &format!(
                        "SELECT COUNT(*), SUM(CASE WHEN outcome != 'ok' THEN 1 ELSE 0 END), COALESCE(AVG(elapsed_ms), 0.0) FROM upstream_calls {where_clause}"
                    ),
                    rusqlite::params_from_iter(bind.iter()),
                    |row| {
                        Ok((
                            row.get(0)?,
                            row.get::<_, Option<i64>>(1)?.unwrap_or(0),
                            row.get(2)?,
                        ))
                    },
                )
                .map_err(sqlite_error)?;

            after_totals();

            if query.include_facets && has_detail_filters {
                let bounded_window_total =
                    bounded_matching_count(conn, &window_where_clause, &window_bind)?;
                ensure_metrics_row_limit("usage facet window", bounded_window_total)?;
            }
            let window_total_calls = if has_detail_filters {
                conn.query_row(
                    &format!("SELECT COUNT(*) FROM upstream_calls {window_where_clause}"),
                    rusqlite::params_from_iter(window_bind.iter()),
                    |row| row.get(0),
                )
                .map_err(sqlite_error)?
            } else {
                total_calls
            };
            if query.include_facets && !has_detail_filters {
                ensure_metrics_row_limit("usage facet window", window_total_calls)?;
            }

            let time_zone = query
                .timezone
                .as_deref()
                .map(str::trim)
                .filter(|name| !name.is_empty())
                .map(|name| {
                    if name.len() > 128 {
                        return Err(ToolError::InvalidParam {
                            message: "timezone must be a valid IANA zone name".to_string(),
                            param: "timezone".to_string(),
                        });
                    }
                    jiff::tz::TimeZone::get(name).map_err(|error| ToolError::InvalidParam {
                        message: format!("invalid IANA timezone {name:?}: {error}"),
                        param: "timezone".to_string(),
                    })
                })
                .transpose()?;
            let offset_seconds = i64::from(query.timezone_offset_minutes) * 60;

            // Stream the ordered rows instead of materializing two full vectors.
            // The exact aggregate row ceiling above bounds the SQLite sort and
            // the iterator keeps host heap use constant.
            let mut latency_stmt = conn
                .prepare(&format!(
                    "SELECT elapsed_ms, ts_unix FROM upstream_calls {where_clause} ORDER BY elapsed_ms ASC"
                ))
                .map_err(sqlite_error)?;
            let latency_rows = latency_stmt
                .query_map(rusqlite::params_from_iter(bind.iter()), |row| {
                    Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?))
                })
                .map_err(sqlite_error)?;
            let mut hourly_counts = [0_i64; 24];
            let rank = |percentile: i64| {
                total_calls
                    .saturating_mul(percentile)
                    .saturating_add(99)
                    .div_euclid(100)
                    .saturating_sub(1)
            };
            let (p50_rank, p95_rank, p99_rank) = (rank(50), rank(95), rank(99));
            let mut p50_elapsed_ms = 0;
            let mut p95_elapsed_ms = 0;
            let mut p99_elapsed_ms = 0;
            for (index, row) in latency_rows.enumerate() {
                let (elapsed_ms, ts_unix) = row.map_err(sqlite_error)?;
                let index = i64::try_from(index).unwrap_or(i64::MAX);
                if index == p50_rank { p50_elapsed_ms = elapsed_ms; }
                if index == p95_rank { p95_elapsed_ms = elapsed_ms; }
                if index == p99_rank { p99_elapsed_ms = elapsed_ms; }
                let hour = if let Some(time_zone) = &time_zone {
                    let timestamp = jiff::Timestamp::from_second(ts_unix).map_err(|error| {
                        ToolError::internal_message(format!(
                            "invalid persisted usage timestamp {ts_unix}: {error}"
                        ))
                    })?;
                    timestamp.to_zoned(time_zone.clone()).hour()
                } else {
                    i8::try_from(
                        ts_unix
                            .saturating_add(offset_seconds)
                            .div_euclid(3600)
                            .rem_euclid(24),
                    )
                    .unwrap_or_default()
                };
                let hour_index = usize::from(u8::try_from(hour).unwrap_or_default());
                hourly_counts[hour_index] += 1;
            }
            let hourly = hourly_counts
                .into_iter()
                .enumerate()
                .map(|(hour, calls)| super::query::UsageHourCount {
                    hour: u8::try_from(hour).unwrap_or_default(),
                    calls,
                })
                .collect::<Vec<_>>();

            let peak_per_min = conn
                .query_row(
                    &format!(
                        "SELECT COALESCE(MAX(calls), 0) FROM (SELECT COUNT(*) AS calls FROM upstream_calls {where_clause} GROUP BY (ts_unix / 60))"
                    ),
                    rusqlite::params_from_iter(bind.iter()),
                    |row| row.get(0),
                )
                .map_err(sqlite_error)?;

            // One dimensional target rollup powers top, least-used, distinct,
            // and stable-target latency rankings. The previous implementation
            // repeated the same grouped scan three times.
            let mut target_stmt = conn
                .prepare(&format!(
                    "SELECT upstream_name, tool_name, capability, operation, subject_scoped, COUNT(*) AS calls, SUM(CASE WHEN outcome != 'ok' THEN 1 ELSE 0 END) AS failed, AVG(elapsed_ms) AS avg_elapsed_ms FROM upstream_calls {where_clause} GROUP BY upstream_name, tool_name, capability, operation, subject_scoped"
                ))
                .map_err(sqlite_error)?;
            let target_rollups = target_stmt
                .query_map(rusqlite::params_from_iter(bind.iter()), |row| {
                    Ok((
                        super::query::UsageToolCount {
                            upstream: row.get(0)?,
                            tool: row.get(1)?,
                            capability: row.get(2)?,
                            operation: row.get(3)?,
                            subject_scoped: row.get(4)?,
                            calls: row.get(5)?,
                            failed: row.get(6)?,
                        },
                        row.get::<_, f64>(7)?,
                    ))
                })
                .map_err(sqlite_error)?
                .collect::<rusqlite::Result<Vec<_>>>()
                .map_err(sqlite_error)?;

            // Discovery/list operations intentionally carry no item target. Keep
            // them in fleet/upstream totals, but keep them out of the top,
            // least-used, slowest, and distinct-tool rankings, which are about
            // user-invoked items.
            let mut ranked = target_rollups
                .iter()
                .filter(|(tool, _)| !tool.tool.is_empty())
                .collect::<Vec<_>>();
            let stable_targets = ranked.iter()
                .map(|(tool, _)| (&tool.upstream, &tool.tool))
                .collect::<BTreeSet<_>>();
            let distinct_tools = i64::try_from(stable_targets.len()).unwrap_or(i64::MAX);

            let by_identity = |left: &super::query::UsageToolCount, right: &super::query::UsageToolCount| {
                left.upstream.cmp(&right.upstream)
                    .then_with(|| left.tool.cmp(&right.tool))
                    .then_with(|| left.capability.cmp(&right.capability))
                    .then_with(|| left.operation.cmp(&right.operation))
                    .then_with(|| left.subject_scoped.cmp(&right.subject_scoped))
            };
            let top_tools = top_n(&mut ranked, |a, b| {
                b.0.calls.cmp(&a.0.calls).then_with(|| by_identity(&a.0, &b.0))
            }).iter().map(|(tool, _)| tool.clone()).collect();
            let least_tools = top_n(&mut ranked, |a, b| {
                a.0.calls.cmp(&b.0.calls).then_with(|| by_identity(&a.0, &b.0))
            }).iter().map(|(tool, _)| tool.clone()).collect();
            let slowest_tools = top_n(&mut ranked, |a, b| {
                b.1.total_cmp(&a.1).then_with(|| by_identity(&a.0, &b.0))
            }).iter().map(|(target, avg)| super::query::UsageLatencyStat {
                upstream: target.upstream.clone(),
                tool: target.tool.clone(),
                capability: target.capability.clone(),
                operation: target.operation.clone(),
                subject_scoped: target.subject_scoped,
                avg_elapsed_ms: *avg,
            }).collect();

            // One actor grouping supplies both the exact distinct count and the
            // top-actor ranking.
            let mut actor_stmt = conn
                .prepare(&format!(
                    "SELECT actor, COUNT(*) AS calls, inbound_actor,actor_kind,surface,client_name,client_version,agent_id,NULL,harness_id,NULL FROM upstream_calls {where_clause} GROUP BY actor,inbound_actor,actor_kind,surface,client_name,client_version,agent_id,harness_id ORDER BY calls DESC, actor ASC"
                ))
                .map_err(sqlite_error)?;
            let actor_counts = actor_stmt
                .query_map(rusqlite::params_from_iter(bind.iter()), |row| {
                    Ok(super::query::UsageActorCount {
                        actor: row.get(0)?,
                        calls: row.get(1)?,
                        attribution: read_attribution(row, 2)?,
                    })
                })
                .map_err(sqlite_error)?
                .collect::<rusqlite::Result<Vec<_>>>()
                .map_err(sqlite_error)?;
            let distinct_actors = i64::try_from(actor_counts.len()).unwrap_or(i64::MAX);
            let mut subjects = std::collections::BTreeMap::<String, i64>::new();
            for actor in &actor_counts {
                if let Some(principal) = actor.attribution.as_ref().and_then(|value| value.inbound_actor.as_ref()) {
                    *subjects.entry(principal.clone()).or_default() += actor.calls;
                }
            }
            let mut actor_populations = std::collections::BTreeMap::<String, i64>::new();
            let mut top_actors = Vec::new();
            for actor in actor_counts {
                let kind = actor.attribution.as_ref().and_then(|value| value.actor_kind.as_deref()).unwrap_or("unknown");
                if kind == "subject" { continue; }
                let count = actor_populations.entry(kind.to_owned()).or_default();
                *count += 1;
                if *count <= super::query::TOP_N as i64 { top_actors.push(actor); }
            }
            actor_populations.insert("subject".into(), i64::try_from(subjects.len()).unwrap_or(i64::MAX));
            let mut ranked_subjects = subjects.into_iter().collect::<Vec<_>>();
            ranked_subjects.sort_by(|left,right|right.1.cmp(&left.1).then_with(||left.0.cmp(&right.0)));
            top_actors.extend(ranked_subjects.into_iter().take(super::query::TOP_N).map(|(actor,calls)|super::query::UsageActorCount {
                attribution: Some(labby_runtime::usage_actor::UsageAttribution { inbound_actor: Some(actor.clone()), actor_kind: Some("subject".into()), ..Default::default() }), actor, calls
            }));

            let error_where = append_usage_predicate(&where_clause, "outcome != 'ok'");
            let mut errors_stmt = conn.prepare(&format!("SELECT outcome, COUNT(*) AS calls FROM upstream_calls {error_where} GROUP BY outcome ORDER BY calls DESC, outcome ASC")).map_err(sqlite_error)?;
            let errors = errors_stmt.query_map(rusqlite::params_from_iter(bind.iter()), |row| Ok(super::query::UsageErrorCount { kind: row.get(0)?, calls: row.get(1)? })).map_err(sqlite_error)?.collect::<rusqlite::Result<Vec<_>>>().map_err(sqlite_error)?;

            let mut upstreams_stmt = conn.prepare(&format!("SELECT upstream_name, COUNT(*) AS calls, SUM(CASE WHEN outcome != 'ok' THEN 1 ELSE 0 END) AS failed, TOTAL(elapsed_ms) / COUNT(*) AS avg_elapsed_ms FROM upstream_calls {where_clause} GROUP BY upstream_name ORDER BY calls DESC, upstream_name ASC")).map_err(sqlite_error)?;
            let upstreams = upstreams_stmt.query_map(rusqlite::params_from_iter(bind.iter()), |row| Ok(super::query::UsageUpstreamCount { upstream: row.get(0)?, calls: row.get(1)?, failed: row.get(2)?, avg_elapsed_ms: row.get(3)?, p50_elapsed_ms: 0 })).map_err(sqlite_error)?.collect::<rusqlite::Result<Vec<_>>>().map_err(sqlite_error)?;
            // Per-upstream median with the window-wide nearest-rank rule:
            // 1-based rank ceil(n * 50 / 100) inside each upstream's ordered calls.
            let mut upstream_p50_stmt = conn.prepare(&format!("SELECT upstream_name, elapsed_ms FROM (SELECT upstream_name, elapsed_ms, ROW_NUMBER() OVER (PARTITION BY upstream_name ORDER BY elapsed_ms ASC) AS call_rank, COUNT(*) OVER (PARTITION BY upstream_name) AS upstream_calls_n FROM upstream_calls {where_clause}) WHERE call_rank = (upstream_calls_n * 50 + 99) / 100")).map_err(sqlite_error)?;
            let upstream_p50: std::collections::HashMap<String, i64> = upstream_p50_stmt.query_map(rusqlite::params_from_iter(bind.iter()), |row| Ok((row.get(0)?, row.get(1)?))).map_err(sqlite_error)?.collect::<rusqlite::Result<_>>().map_err(sqlite_error)?;
            let upstreams = upstreams.into_iter().map(|mut upstream| { upstream.p50_elapsed_ms = upstream_p50.get(&upstream.upstream).copied().unwrap_or_default(); upstream }).collect::<Vec<_>>();

            let client_edges = if query.include_client_edges {
                // One bounded grouping inside the same read transaction, under the
                // same route, attribution and detail predicates as every total.
                let mut edge_bind = bind.clone();
                edge_bind.push(rusqlite::types::Value::Integer(
                    i64::try_from(super::query::MAX_CLIENT_EDGES + 1).unwrap_or(i64::MAX),
                ));
                let limit_param = edge_bind.len();
                let mut edge_stmt = conn.prepare(&format!("SELECT inbound_actor, client_name, client_version, authorized_client_id, network_origin, agent_id, upstream_name, COUNT(*) AS calls, SUM(CASE WHEN outcome != 'ok' THEN 1 ELSE 0 END) AS failed, TOTAL(elapsed_ms) / COUNT(*) AS avg_elapsed_ms FROM upstream_calls {where_clause} GROUP BY inbound_actor, client_name, client_version, authorized_client_id, network_origin, agent_id, upstream_name ORDER BY calls DESC, upstream_name ASC LIMIT ?{limit_param}")).map_err(sqlite_error)?;
                let mut edges = edge_stmt.query_map(rusqlite::params_from_iter(edge_bind.iter()), |row| Ok(super::query::UsageClientEdge {
                    inbound_actor: row.get(0)?,
                    client_name: row.get(1)?,
                    client_version: row.get(2)?,
                    authorized_client_id: row.get(3)?,
                    network_origin: row.get(4)?,
                    agent_id: row.get(5)?,
                    upstream: row.get(6)?,
                    calls: row.get(7)?,
                    failed: row.get(8)?,
                    avg_elapsed_ms: row.get(9)?,
                })).map_err(sqlite_error)?.collect::<rusqlite::Result<Vec<_>>>().map_err(sqlite_error)?;
                let truncated = edges.len() > super::query::MAX_CLIENT_EDGES;
                edges.truncate(super::query::MAX_CLIENT_EDGES);
                Some((edges, truncated))
            } else {
                None
            };

            let mut upstream_timeseries = query.include_upstream_timeseries.then(std::collections::BTreeMap::new);
            let timeseries = if query.bucket_count > 0 {
                if let (Some(since), Some(until)) = (query.since_unix, query.until_unix) {
                    let count = query.bucket_count.clamp(1, super::query::MAX_METRICS_BUCKETS);
                    let span = until.saturating_sub(since);
                    if span > 0 {
                        let count_i64 = i64::try_from(count).unwrap_or(i64::MAX);
                        let width = span
                            .saturating_add(count_i64.saturating_sub(1))
                            .div_euclid(count_i64);
                        let mut buckets = (0..count)
                            .map(|index| super::query::UsageTimeBucket {
                                ts_unix: since.saturating_add(
                                    i64::try_from(index)
                                        .unwrap_or(i64::MAX)
                                        .saturating_mul(width),
                                ),
                                calls: 0,
                                failed: 0,
                                outcomes: Vec::new(),
                            })
                            .collect::<Vec<_>>();
                        let mut bucket_bind = bind.clone();
                        bucket_bind.push(rusqlite::types::Value::Integer((count - 1) as i64)); let max_index_param = bucket_bind.len();
                        bucket_bind.push(rusqlite::types::Value::Integer(since)); let since_param = bucket_bind.len();
                        bucket_bind.push(rusqlite::types::Value::Integer(width)); let width_param = bucket_bind.len();
                        // Classify inside the existing bucket aggregate so the result is
                        // bounded to six outcome rows per bucket even if a damaged or
                        // future database contains arbitrary outcome strings.
                        let outcome_category = "CASE WHEN outcome = 'ok' THEN 'succeeded' WHEN outcome IN ('timeout', 'connect_timeout') THEN 'timeout' WHEN outcome IN ('response_too_large', 'result_too_large') THEN 'response_too_large' WHEN outcome IN ('connect_error', 'connection_error', 'connection_refused', 'dns_error', 'network_error', 'bad_gateway') THEN 'connection_failed' WHEN outcome IN ('upstream_error', 'server_error', 'tool_error') THEN 'upstream_error' ELSE 'unknown' END";
                        let mut bucket_stmt = conn.prepare(&format!("SELECT MIN(?{max_index_param}, ((ts_unix - ?{since_param}) / ?{width_param})) AS bucket_index, {outcome_category} AS outcome_category, COUNT(*) AS calls FROM upstream_calls {where_clause} GROUP BY bucket_index, outcome_category ORDER BY bucket_index ASC, outcome_category ASC")).map_err(sqlite_error)?;
                        let rows = bucket_stmt.query_map(rusqlite::params_from_iter(bucket_bind.iter()), |row| Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?, row.get::<_, i64>(2)?))).map_err(sqlite_error)?.collect::<rusqlite::Result<Vec<_>>>().map_err(sqlite_error)?;
                        for (index, kind, calls) in rows {
                            if let Ok(index) = usize::try_from(index) && let Some(bucket) = buckets.get_mut(index) {
                                bucket.calls += calls;
                                if kind != "succeeded" { bucket.failed += calls; }
                                bucket.outcomes.push(super::query::UsageOutcomeCount { kind, calls });
                            }
                        }
                        if let Some(series) = upstream_timeseries.as_mut() {
                            // One bounded grouping, inside the existing read transaction.
                            // Reuse every route, attribution, and detail predicate.
                            let mut selected = Vec::new();
                            for upstream in upstreams.iter().take(4) {
                                bucket_bind.push(rusqlite::types::Value::Text(upstream.upstream.clone()));
                                selected.push(format!("?{}", bucket_bind.len()));
                                series.insert(upstream.upstream.clone(), buckets.iter().map(|bucket| super::query::UsageTimeBucket {
                                    ts_unix: bucket.ts_unix, calls: 0, failed: 0, outcomes: Vec::new(),
                                }).collect::<Vec<_>>());
                            }
                            if !selected.is_empty() {
                                let selected_where = append_usage_predicate(&where_clause, &format!("upstream_name IN ({})", selected.join(",")));
                                let mut statement = conn.prepare(&format!("SELECT upstream_name, MIN(?{max_index_param}, ((ts_unix - ?{since_param}) / ?{width_param})) AS bucket_index, COUNT(*), SUM(CASE WHEN outcome != 'ok' THEN 1 ELSE 0 END) FROM upstream_calls {selected_where} GROUP BY upstream_name, bucket_index")).map_err(sqlite_error)?;
                                let rows = statement.query_map(rusqlite::params_from_iter(bucket_bind.iter()), |row| Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?, row.get::<_, i64>(2)?, row.get::<_, i64>(3)?))).map_err(sqlite_error)?;
                                for row in rows {
                                    let (name, index, calls, failed) = row.map_err(sqlite_error)?;
                                    if let Some(bucket) = series.get_mut(&name).and_then(|buckets| usize::try_from(index).ok().and_then(|index| buckets.get_mut(index))) {
                                        bucket.calls = calls;
                                        bucket.failed = failed;
                                    }
                                }
                            }
                        }
                        buckets
                    } else { Vec::new() }
                } else { Vec::new() }
            } else { Vec::new() };

            let facets = if query.include_facets {
                let limit = super::query::MAX_METRICS_FACETS + 1;
                let mut tools_stmt = conn.prepare(&format!("SELECT DISTINCT upstream_name, tool_name FROM upstream_calls {window_where_clause} ORDER BY upstream_name ASC, tool_name ASC LIMIT {limit}")).map_err(sqlite_error)?;
                let tools = tools_stmt.query_map(rusqlite::params_from_iter(window_bind.iter()), |row| Ok(super::query::UsageToolFacet { upstream: row.get(0)?, tool: row.get(1)? })).map_err(sqlite_error)?.collect::<rusqlite::Result<Vec<_>>>().map_err(sqlite_error)?;
                let mut capabilities_stmt = conn.prepare(&format!("SELECT DISTINCT capability FROM upstream_calls {window_where_clause} ORDER BY capability ASC LIMIT {limit}")).map_err(sqlite_error)?;
                let capabilities = capabilities_stmt.query_map(rusqlite::params_from_iter(window_bind.iter()), |row| row.get(0)).map_err(sqlite_error)?.collect::<rusqlite::Result<Vec<String>>>().map_err(sqlite_error)?;
                let mut operations_stmt = conn.prepare(&format!("SELECT DISTINCT operation FROM upstream_calls {window_where_clause} ORDER BY operation ASC LIMIT {limit}")).map_err(sqlite_error)?;
                let operations = operations_stmt.query_map(rusqlite::params_from_iter(window_bind.iter()), |row| row.get(0)).map_err(sqlite_error)?.collect::<rusqlite::Result<Vec<String>>>().map_err(sqlite_error)?;
                let mut subject_scopes_stmt = conn.prepare(&format!("SELECT DISTINCT subject_scoped FROM upstream_calls {window_where_clause} ORDER BY subject_scoped ASC LIMIT 3")).map_err(sqlite_error)?;
                let subject_scopes = subject_scopes_stmt.query_map(rusqlite::params_from_iter(window_bind.iter()), |row| row.get(0)).map_err(sqlite_error)?.collect::<rusqlite::Result<Vec<bool>>>().map_err(sqlite_error)?;
                let mut actors_stmt = conn.prepare(&format!("SELECT DISTINCT actor FROM upstream_calls {window_where_clause} ORDER BY actor ASC LIMIT {limit}")).map_err(sqlite_error)?;
                let actors = actors_stmt.query_map(rusqlite::params_from_iter(window_bind.iter()), |row| row.get(0)).map_err(sqlite_error)?.collect::<rusqlite::Result<Vec<String>>>().map_err(sqlite_error)?;
                let mut upstreams_stmt = conn.prepare(&format!("SELECT DISTINCT upstream_name FROM upstream_calls {window_where_clause} ORDER BY upstream_name ASC LIMIT {limit}")).map_err(sqlite_error)?;
                let upstreams = upstreams_stmt.query_map(rusqlite::params_from_iter(window_bind.iter()), |row| row.get(0)).map_err(sqlite_error)?.collect::<rusqlite::Result<Vec<String>>>().map_err(sqlite_error)?;
                let mut outcomes_stmt = conn.prepare(&format!("SELECT DISTINCT outcome FROM upstream_calls {window_where_clause} ORDER BY outcome ASC LIMIT {limit}")).map_err(sqlite_error)?;
                let outcomes = outcomes_stmt.query_map(rusqlite::params_from_iter(window_bind.iter()), |row| row.get(0)).map_err(sqlite_error)?.collect::<rusqlite::Result<Vec<String>>>().map_err(sqlite_error)?;
                ensure_facet_limit("tools", tools.len())?;
                ensure_facet_limit("capabilities", capabilities.len())?;
                ensure_facet_limit("operations", operations.len())?;
                ensure_facet_limit("actors", actors.len())?;
                ensure_facet_limit("upstreams", upstreams.len())?;
                ensure_facet_limit("outcomes", outcomes.len())?;
                super::query::UsageFacets { tools, capabilities, operations, subject_scopes, actors, upstreams, outcomes }
            } else { super::query::UsageFacets::default() };

            Ok(super::query::UsageMetrics { window_total_calls, total_calls, error_calls, avg_elapsed_ms, p50_elapsed_ms, p95_elapsed_ms, p99_elapsed_ms, distinct_tools, distinct_actors, actor_populations, peak_per_min, top_tools, least_tools, top_actors, slowest_tools, errors, upstreams, hourly, timeseries, upstream_timeseries, client_edges, facets })
            })();
            match result {
                Ok(metrics) => {
                    tx.commit().map_err(sqlite_error)?;
                    Ok(metrics)
                }
                Err(error) => Err(error),
            }
        }).await
    }

    /// Returns a keyset-paginated page, an optional total, and the next cursor.
    pub async fn list_calls(
        &self,
        query: super::query::UsageCallsQuery,
    ) -> Result<
        (
            Vec<super::query::UpstreamCallRecordView>,
            Option<i64>,
            Option<super::query::UsageCursor>,
        ),
        ToolError,
    > {
        let (rows, total, cursor, _) = self.list_calls_with_ingestion_watermark(query).await?;
        Ok((rows, total, cursor))
    }

    /// The optional marker is present only for an unfiltered, first-row poll.
    /// Its inner `None` means that no calls exist in the current snapshot.
    pub async fn list_calls_with_ingestion_watermark(
        &self,
        query: super::query::UsageCallsQuery,
    ) -> Result<
        (
            Vec<super::query::UpstreamCallRecordView>,
            Option<i64>,
            Option<super::query::UsageCursor>,
            Option<Option<i64>>,
        ),
        ToolError,
    > {
        self.with_conn(move |conn| {
            let tx = conn.unchecked_transaction().map_err(sqlite_error)?;
            let conn = &*tx;
            let (where_clause, mut bind) = usage_where_clause(
                &query.since_unix,
                &query.until_unix,
                &query.upstream,
                &query.tool,
                &query.capability,
                &query.operation,
                &query.subject_scoped,
                &query.actor,
                &query.client_name,
                &query.client_version,
                &query.agent_id,
                &query.outcome,
                &query.search,
                &query.allowed_upstreams,
            );
            // Never attach a global marker to a filtered or route-scoped page.
            let include_ingestion_watermark = where_clause.is_empty()
                && query.cursor.is_none()
                && query.limit == 1
                && !query.include_total;

            let total = if query.include_total {
                Some(
                    conn.query_row(
                        &format!("SELECT COUNT(*) FROM upstream_calls {where_clause}"),
                        rusqlite::params_from_iter(bind.iter()),
                        |row| row.get(0),
                    )
                    .map_err(sqlite_error)?,
                )
            } else {
                None
            };

            let mut page_where = where_clause;
            if let Some(cursor) = query.cursor {
                let prefix = if page_where.is_empty() {
                    "WHERE"
                } else {
                    "AND"
                };
                page_where.push_str(&format!(
                    " {prefix} (ts_unix < ?{} OR (ts_unix = ?{} AND id < ?{}))",
                    bind.len() + 1,
                    bind.len() + 2,
                    bind.len() + 3,
                ));
                bind.push(rusqlite::types::Value::Integer(cursor.ts_unix));
                bind.push(rusqlite::types::Value::Integer(cursor.ts_unix));
                bind.push(rusqlite::types::Value::Integer(cursor.id));
            }

            // Defense-in-depth: clamp here too, regardless of whether the
            // caller (`gateway/manager/usage.rs`) already clamped.
            let limit = query.limit.clamp(1, super::query::MAX_CALLS_LIMIT);
            bind.push(rusqlite::types::Value::Integer(
                limit.saturating_add(1) as i64
            ));
            let mut stmt = conn
                .prepare(&format!(
                    "SELECT id, ts_unix, upstream_name, tool_name, capability, operation, \
                     subject_scoped, actor, outcome, elapsed_ms, response_bytes, inbound_actor,actor_kind,surface,client_name,client_version,agent_id,task_id,harness_id,upstream_subject_tag,network_origin,authorized_client_id \
                     FROM upstream_calls {page_where} \
                     ORDER BY ts_unix DESC, id DESC LIMIT ?{}",
                    bind.len()
                ))
                .map_err(sqlite_error)?;
            let rows = stmt
                .query_map(rusqlite::params_from_iter(bind.iter()), |row| {
                    Ok(super::query::UpstreamCallRecordView {
                        id: row.get(0)?,
                        ts_unix: row.get(1)?,
                        upstream: row.get(2)?,
                        tool: row.get(3)?,
                        capability: row.get(4)?,
                        operation: row.get(5)?,
                        subject_scoped: row.get(6)?,
                        actor: row.get(7)?,
                        outcome: row.get(8)?,
                        elapsed_ms: row.get(9)?,
                        response_bytes: row.get(10)?,
                        attribution: read_attribution_columns(row, 11, true)?,
                    })
                })
                .map_err(sqlite_error)?
                .collect::<rusqlite::Result<Vec<_>>>()
                .map_err(sqlite_error)?;

            let mut rows = rows;
            let has_more = rows.len() > limit;
            rows.truncate(limit);
            let next_cursor = has_more.then(|| {
                let last = rows.last().expect("has_more implies a non-empty page");
                super::query::UsageCursor {
                    ts_unix: last.ts_unix,
                    id: last.id,
                }
            });

            drop(stmt);
            // The page and marker share this read transaction's SQLite snapshot.
            // MAX(id) uses the INTEGER PRIMARY KEY index, regardless of ts_unix.
            // AUTOINCREMENT prevents reuse after pruning, while an empty table
            // reports null. This is an insertion marker, not a prune revision.
            let ingestion_watermark = if include_ingestion_watermark {
                Some(
                    conn.query_row("SELECT MAX(id) FROM upstream_calls", [], |row| row.get(0))
                        .map_err(sqlite_error)?,
                )
            } else {
                None
            };
            let result = (rows, total, next_cursor, ingestion_watermark);
            tx.commit().map_err(sqlite_error)?;
            Ok(result)
        })
        .await
    }
}

// Partition the same borrowed rollups for each ranking, sorting only the winners.
fn top_n<T>(rows: &mut [T], compare: impl Fn(&T, &T) -> std::cmp::Ordering) -> &[T] {
    let winners = if rows.len() > super::query::TOP_N {
        rows.select_nth_unstable_by(super::query::TOP_N, &compare).0
    } else {
        rows
    };
    winners.sort_unstable_by(compare);
    winners
}

/// Build a `WHERE ...` clause (or empty string) plus its positional bind
/// values for the optional since/until/upstream filters shared by `metrics`
/// and `list_calls`, plus an optional `allowed_upstreams` allowlist (used to
/// enforce route scope for scoped callers — see `gateway/manager/usage.rs`).
fn append_usage_predicate(where_clause: &str, predicate: &str) -> String {
    if where_clause.is_empty() {
        format!("WHERE {predicate}")
    } else {
        format!("{where_clause} AND {predicate}")
    }
}

fn ensure_facet_limit(name: &str, count: usize) -> Result<(), ToolError> {
    if count <= super::query::MAX_METRICS_FACETS as usize {
        Ok(())
    } else {
        Err(ToolError::InvalidParam {
            message: format!(
                "usage {name} facet exceeds {} distinct values; narrow the time window",
                super::query::MAX_METRICS_FACETS
            ),
            param: "include_facets".to_string(),
        })
    }
}

fn ensure_metrics_row_limit(name: &str, count: i64) -> Result<(), ToolError> {
    if count <= super::query::MAX_METRICS_MATCHING_ROWS {
        Ok(())
    } else {
        Err(ToolError::InvalidParam {
            message: format!(
                "{name} matches {count} rows; narrow the time window or filters to at most {} rows",
                super::query::MAX_METRICS_MATCHING_ROWS
            ),
            param: "since_unix".to_string(),
        })
    }
}

fn bounded_matching_count(
    conn: &Connection,
    where_clause: &str,
    bind: &[rusqlite::types::Value],
) -> Result<i64, ToolError> {
    let mut bounded_bind = bind.to_vec();
    bounded_bind.push(rusqlite::types::Value::Integer(
        super::query::MAX_METRICS_MATCHING_ROWS.saturating_add(1),
    ));
    conn.query_row(
        &format!(
            "SELECT COUNT(*) FROM (SELECT 1 FROM upstream_calls {where_clause} LIMIT ?{})",
            bounded_bind.len()
        ),
        rusqlite::params_from_iter(bounded_bind.iter()),
        |row| row.get(0),
    )
    .map_err(sqlite_error)
}

fn escape_like_pattern(value: &str) -> String {
    let mut escaped = String::with_capacity(value.len());
    for ch in value.chars() {
        match ch {
            '\\' => escaped.push_str("\\\\"),
            '%' => escaped.push_str("\\%"),
            '_' => escaped.push_str("\\_"),
            _ => escaped.push(ch),
        }
    }
    escaped
}

fn usage_where_clause(
    since_unix: &Option<i64>,
    until_unix: &Option<i64>,
    upstream: &Option<String>,
    tool: &Option<String>,
    capability: &Option<String>,
    operation: &Option<String>,
    subject_scoped: &Option<bool>,
    actor: &Option<String>,
    client_name: &Option<String>,
    client_version: &Option<String>,
    agent_id: &Option<String>,
    outcome: &Option<String>,
    search: &Option<String>,
    allowed_upstreams: &Option<Vec<String>>,
) -> (String, Vec<rusqlite::types::Value>) {
    let mut clauses = Vec::new();
    let mut bind = Vec::new();
    if let Some(since) = since_unix {
        clauses.push(format!("ts_unix >= ?{}", bind.len() + 1));
        bind.push(rusqlite::types::Value::Integer(*since));
    }
    if let Some(until) = until_unix {
        clauses.push(format!("ts_unix <= ?{}", bind.len() + 1));
        bind.push(rusqlite::types::Value::Integer(*until));
    }
    if let Some(upstream) = upstream {
        clauses.push(format!("upstream_name = ?{}", bind.len() + 1));
        bind.push(rusqlite::types::Value::Text(upstream.clone()));
    }
    if let Some(tool) = tool {
        clauses.push(format!(
            "(upstream_name || '::' || tool_name) = ?{}",
            bind.len() + 1
        ));
        bind.push(rusqlite::types::Value::Text(tool.clone()));
    }
    if let Some(capability) = capability {
        clauses.push(format!("capability = ?{}", bind.len() + 1));
        bind.push(rusqlite::types::Value::Text(capability.clone()));
    }
    if let Some(operation) = operation {
        clauses.push(format!("operation = ?{}", bind.len() + 1));
        bind.push(rusqlite::types::Value::Text(operation.clone()));
    }
    if let Some(subject_scoped) = subject_scoped {
        clauses.push(format!("subject_scoped = ?{}", bind.len() + 1));
        bind.push(rusqlite::types::Value::Integer(i64::from(*subject_scoped)));
    }
    if let Some(actor) = actor {
        clauses.push(format!("actor = ?{}", bind.len() + 1));
        bind.push(rusqlite::types::Value::Text(actor.clone()));
    }
    if let Some(client_name) = client_name {
        clauses.push(format!("client_name = ?{}", bind.len() + 1));
        bind.push(rusqlite::types::Value::Text(client_name.clone()));
    }
    if let Some(client_version) = client_version {
        clauses.push(format!("client_version = ?{}", bind.len() + 1));
        bind.push(rusqlite::types::Value::Text(client_version.clone()));
    }
    if let Some(agent_id) = agent_id {
        clauses.push(format!("agent_id = ?{}", bind.len() + 1));
        bind.push(rusqlite::types::Value::Text(agent_id.clone()));
    }
    if let Some(outcome) = outcome {
        if outcome == "failed" {
            clauses.push("outcome != 'ok'".to_string());
        } else {
            clauses.push(format!("outcome = ?{}", bind.len() + 1));
            bind.push(rusqlite::types::Value::Text(outcome.clone()));
        }
    }
    if let Some(search) = search
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        clauses.push(format!(
            "LOWER(upstream_name || ' ' || tool_name || ' ' || capability || ' ' || operation || ' ' || actor || ' ' || outcome) LIKE ?{} ESCAPE char(92)",
            bind.len() + 1
        ));
        bind.push(rusqlite::types::Value::Text(format!(
            "%{}%",
            escape_like_pattern(&search.to_lowercase())
        )));
    }
    if let Some(allowed) = allowed_upstreams {
        if allowed.is_empty() {
            clauses.push("1 = 0".to_string());
        } else {
            let placeholders: Vec<String> = allowed
                .iter()
                .map(|name| {
                    bind.push(rusqlite::types::Value::Text(name.clone()));
                    format!("?{}", bind.len())
                })
                .collect();
            clauses.push(format!("upstream_name IN ({})", placeholders.join(", ")));
        }
    }
    if clauses.is_empty() {
        (String::new(), bind)
    } else {
        (format!("WHERE {}", clauses.join(" AND ")), bind)
    }
}
pub(crate) fn sqlite_error(error: rusqlite::Error) -> ToolError {
    storage_error(format!("sqlite error: {error}"))
}

fn storage_error(message: String) -> ToolError {
    ToolError::Sdk {
        sdk_kind: "usage_store_error".to_string(),
        message,
    }
}

#[cfg(test)]
#[path = "store"]
mod tests {
    mod rankings;

    use super::UsageStore;
    use crate::usage::types::UpstreamCallRecord;

    fn sample_record(ts_unix: i64) -> UpstreamCallRecord {
        UpstreamCallRecord {
            ts_unix,
            upstream_name: "github".to_string(),
            tool_name: "search_repos".to_string(),
            capability: "tools".to_string(),
            operation: "tool.call".to_string(),
            subject_scoped: false,
            actor: "unattributed".to_string(),
            attribution: None,
            outcome: "ok".to_string(),
            elapsed_ms: 42,
            response_bytes: Some(512),
        }
    }

    #[tokio::test]
    async fn relative_database_path_opens() {
        let dir = tempfile::tempdir_in(".").unwrap();
        let name = dir.path().file_name().unwrap();
        let store = UsageStore::open(std::path::Path::new(name).join("usage.db")).await;
        assert!(store.is_ok(), "{:?}", store.err());
    }

    #[tokio::test]
    async fn record_call_persists_and_is_queryable_by_count() {
        let dir = tempfile::tempdir().unwrap();
        let store = UsageStore::open(dir.path().join("usage.db")).await.unwrap();

        store.record_call(sample_record(1_000)).await.unwrap();
        store.record_call(sample_record(1_001)).await.unwrap();

        let count: i64 = store
            .with_conn(|conn| {
                conn.query_row("SELECT COUNT(*) FROM upstream_calls", [], |row| row.get(0))
                    .map_err(super::sqlite_error)
            })
            .await
            .unwrap();
        assert_eq!(count, 2);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn usage_database_is_created_owner_only_and_rejects_symlink_paths() {
        use std::os::unix::fs::PermissionsExt as _;

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("usage.db");
        let store = UsageStore::open(path.clone()).await.unwrap();
        assert_eq!(
            std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        drop(store);

        let target = dir.path().join("target.db");
        std::fs::write(&target, b"not sqlite").unwrap();
        let link = dir.path().join("usage-link.db");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        assert!(UsageStore::open(link).await.is_err());
    }

    #[tokio::test]
    async fn usage_v3_migration_preserves_legacy_and_new_attribution_on_reopen() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("v2.db");
        let connection = rusqlite::Connection::open(&path).unwrap();
        connection.execute_batch("PRAGMA user_version=2;
            CREATE TABLE upstream_calls(id INTEGER PRIMARY KEY AUTOINCREMENT,ts_unix INTEGER NOT NULL,upstream_name TEXT NOT NULL,tool_name TEXT NOT NULL,capability TEXT NOT NULL DEFAULT 'tools',operation TEXT NOT NULL DEFAULT 'tool.call',subject_scoped INTEGER NOT NULL DEFAULT 0,actor TEXT NOT NULL DEFAULT 'unattributed',outcome TEXT NOT NULL,elapsed_ms INTEGER NOT NULL,response_bytes INTEGER);
            INSERT INTO upstream_calls(ts_unix,upstream_name,tool_name,actor,outcome,elapsed_ms) VALUES(100,'server','tool','legacy-oauth-tag','ok',7);").unwrap();
        drop(connection);
        let store = UsageStore::open(path.clone()).await.unwrap();
        let mut record = sample_record(200);
        record.actor = "sub:verified".into();
        record.attribution = Some(labby_runtime::usage_actor::UsageAttribution::inbound(
            Some("sub:verified".into()),
            "mcp",
            Some(("Example client", "1.2")),
        ));
        store.record_call(record).await.unwrap();
        drop(store);
        for _ in 0..2 {
            let store = UsageStore::open(path.clone()).await.unwrap();
            let (rows, _, _) = store
                .list_calls(super::super::query::UsageCallsQuery {
                    limit: 10,
                    ..Default::default()
                })
                .await
                .unwrap();
            assert_eq!(rows.len(), 2);
            assert_eq!(
                rows[0].attribution.as_ref().unwrap().client_name.as_deref(),
                Some("Example client")
            );
            assert_eq!(rows[1].actor, "legacy-oauth-tag");
            assert_eq!(rows[1].attribution, None);
            let version = store
                .with_conn(|connection| {
                    connection
                        .pragma_query_value(None, "user_version", |row| row.get::<_, i64>(0))
                        .map_err(super::sqlite_error)
                })
                .await
                .unwrap();
            assert_eq!(version, super::SCHEMA_VERSION);
        }
    }

    #[tokio::test]
    async fn migrate_v4_adds_origin_columns_to_a_v3_database() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("v3.db");
        let connection = rusqlite::Connection::open(&path).unwrap();
        connection.execute_batch("PRAGMA user_version=3;
            CREATE TABLE upstream_calls(id INTEGER PRIMARY KEY AUTOINCREMENT,ts_unix INTEGER NOT NULL,upstream_name TEXT NOT NULL,tool_name TEXT NOT NULL,capability TEXT NOT NULL DEFAULT 'tools',operation TEXT NOT NULL DEFAULT 'tool.call',subject_scoped INTEGER NOT NULL DEFAULT 0,actor TEXT NOT NULL DEFAULT 'unattributed',outcome TEXT NOT NULL,elapsed_ms INTEGER NOT NULL,response_bytes INTEGER,inbound_actor TEXT,actor_kind TEXT,surface TEXT,client_name TEXT,client_version TEXT,agent_id TEXT,task_id TEXT,harness_id TEXT,upstream_subject_tag TEXT);
            INSERT INTO upstream_calls(ts_unix,upstream_name,tool_name,actor,outcome,elapsed_ms) VALUES(100,'server','tool','legacy','ok',7);").unwrap();
        drop(connection);
        let store = UsageStore::open(path).await.unwrap();
        let (columns, version) = store
            .with_conn(|connection| {
                let mut statement = connection
                    .prepare("PRAGMA table_info(upstream_calls)")
                    .map_err(super::sqlite_error)?;
                let columns = statement
                    .query_map([], |row| row.get::<_, String>(1))
                    .map_err(super::sqlite_error)?
                    .collect::<rusqlite::Result<Vec<_>>>()
                    .map_err(super::sqlite_error)?;
                let version = connection
                    .pragma_query_value(None, "user_version", |row| row.get::<_, i64>(0))
                    .map_err(super::sqlite_error)?;
                Ok((columns, version))
            })
            .await
            .unwrap();
        assert!(columns.iter().any(|c| c == "network_origin"));
        assert!(columns.iter().any(|c| c == "authorized_client_id"));
        assert_eq!(version, 4);
    }

    #[tokio::test]
    async fn record_call_persists_network_origin_and_authorized_client() {
        let dir = tempfile::tempdir().unwrap();
        let store = UsageStore::open(dir.path().join("usage.db")).await.unwrap();
        let mut record = sample_record(1_000);
        record.attribution = Some(labby_runtime::usage_actor::UsageAttribution {
            inbound_actor: Some("sub:a".into()),
            client_name: Some("claude-code".into()),
            network_origin: Some("100.64.0.7".into()),
            authorized_client_id: Some("oauth-client".into()),
            ..Default::default()
        });
        store.record_call(record).await.unwrap();
        let (rows, _, _) = store
            .list_calls(super::super::query::UsageCallsQuery {
                limit: 10,
                ..Default::default()
            })
            .await
            .unwrap();
        let attribution = rows[0].attribution.as_ref().unwrap();
        assert_eq!(attribution.network_origin.as_deref(), Some("100.64.0.7"));
        assert_eq!(
            attribution.authorized_client_id.as_deref(),
            Some("oauth-client")
        );
    }

    #[tokio::test]
    async fn oversized_network_origin_is_rejected_by_the_check_constraint() {
        let dir = tempfile::tempdir().unwrap();
        let store = UsageStore::open(dir.path().join("usage.db")).await.unwrap();
        let mut record = sample_record(1_000);
        record.attribution = Some(labby_runtime::usage_actor::UsageAttribution {
            network_origin: Some("x".repeat(65)),
            ..Default::default()
        });
        assert!(store.record_call(record).await.is_err());
    }

    #[tokio::test]
    async fn open_migrates_v1_usage_rows_without_losing_history() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("usage.db");
        {
            let conn = rusqlite::Connection::open(&path).unwrap();
            conn.execute_batch(
                "PRAGMA user_version = 1;
                 CREATE TABLE upstream_calls (
                    id INTEGER PRIMARY KEY AUTOINCREMENT,
                    ts_unix INTEGER NOT NULL,
                    upstream_name TEXT NOT NULL,
                    tool_name TEXT NOT NULL,
                    actor TEXT NOT NULL DEFAULT 'unattributed',
                    outcome TEXT NOT NULL,
                    elapsed_ms INTEGER NOT NULL
                 );
                 INSERT INTO upstream_calls
                    (ts_unix, upstream_name, tool_name, actor, outcome, elapsed_ms)
                 VALUES (1000, 'github', 'search_repos', 'unattributed', 'ok', 42);",
            )
            .unwrap();
        }

        let store = UsageStore::open(path).await.unwrap();
        let rows = store
            .list_calls(super::super::query::UsageCallsQuery {
                limit: 10,
                ..Default::default()
            })
            .await
            .unwrap()
            .0;

        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].capability, "tools");
        assert_eq!(rows[0].operation, "tool.call");
        assert!(!rows[0].subject_scoped);
        assert_eq!(rows[0].response_bytes, None);
    }

    #[tokio::test]
    async fn prune_older_than_deletes_only_stale_rows() {
        let dir = tempfile::tempdir().unwrap();
        let store = UsageStore::open(dir.path().join("usage.db")).await.unwrap();

        store.record_call(sample_record(100)).await.unwrap();
        store.record_call(sample_record(200)).await.unwrap();

        let deleted = store.prune_older_than(150).await.unwrap();
        assert_eq!(deleted, 1);

        let count: i64 = store
            .with_conn(|conn| {
                conn.query_row("SELECT COUNT(*) FROM upstream_calls", [], |row| row.get(0))
                    .map_err(super::sqlite_error)
            })
            .await
            .unwrap();
        assert_eq!(count, 1);
    }

    /// Exercises the loop-until-zero batching logic in `prune_older_than` with
    /// several successive stale rows (well under one batch), proving the loop
    /// terminates and deletes everything below cutoff, not just one batch.
    #[tokio::test]
    async fn prune_older_than_loops_until_all_stale_rows_are_gone() {
        let dir = tempfile::tempdir().unwrap();
        let store = UsageStore::open(dir.path().join("usage.db")).await.unwrap();

        for ts in 0..10 {
            store.record_call(sample_record(ts)).await.unwrap();
        }
        store.record_call(sample_record(1_000)).await.unwrap();

        let deleted = store.prune_older_than(500).await.unwrap();
        assert_eq!(deleted, 10);

        let count: i64 = store
            .with_conn(|conn| {
                conn.query_row("SELECT COUNT(*) FROM upstream_calls", [], |row| row.get(0))
                    .map_err(super::sqlite_error)
            })
            .await
            .unwrap();
        assert_eq!(count, 1);
    }

    #[tokio::test]
    async fn metrics_server_sample_keeps_snapshot_during_insertion_and_pruning() {
        use super::super::query::UsageMetricsQuery;
        for prune in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("usage.db");
            let store = UsageStore::open(path.clone()).await.unwrap();
            for name in ["a", "a", "a", "a", "a", "b", "c", "d", "e", "z"] {
                let mut row = sample_record(1_000);
                row.upstream_name = name.into();
                store.record_call(row).await.unwrap();
            }
            let query = UsageMetricsQuery {
                since_unix: Some(900),
                until_unix: Some(1_100),
                bucket_count: 1,
                include_upstream_timeseries: true,
                ..Default::default()
            };
            let sample = store.metrics_in_snapshot(query.clone(), move || {
                let writer = rusqlite::Connection::open(path).unwrap();
                if prune {
                    writer.execute("DELETE FROM upstream_calls WHERE id = (SELECT MIN(id) FROM upstream_calls WHERE upstream_name = 'a')", []).unwrap();
                } else {
                    writer.execute("INSERT INTO upstream_calls (ts_unix, upstream_name, tool_name, capability, operation, subject_scoped, actor, outcome, elapsed_ms) VALUES (1000, 'a', 'test', 'tools', 'tool.call', 0, 'unattributed', 'ok', 1)", []).unwrap();
                }
            }).await.unwrap();
            assert_eq!(sample.total_calls, 10);
            let series = sample.upstream_timeseries.unwrap();
            assert_eq!(series["a"][0].calls, 5);
            let known: i64 = series.values().map(|buckets| buckets[0].calls).sum();
            assert_eq!(
                sample.timeseries[0].calls - known,
                2,
                "Other is pinned even when the changed known sum would fit under the old total"
            );
            let next = store.metrics(query).await.unwrap();
            assert_eq!(next.total_calls, if prune { 9 } else { 11 });
            assert_eq!(
                next.upstream_timeseries.unwrap()["a"][0].calls,
                if prune { 4 } else { 6 }
            );
        }
    }

    #[tokio::test]
    async fn metrics_upstream_timeseries_is_opt_in_bounded_and_scoped() {
        use super::super::query::{MAX_METRICS_BUCKETS, UsageMetricsQuery};
        let dir = tempfile::tempdir().unwrap();
        let store = UsageStore::open(dir.path().join("usage.db")).await.unwrap();
        for index in 0..6 {
            let mut row = sample_record(1_000);
            row.upstream_name = format!("server-{index}");
            store.record_call(row).await.unwrap();
        }
        let mut excluded = sample_record(1_000);
        excluded.upstream_name = "server-5".into();
        excluded.actor = "another-actor".into();
        store.record_call(excluded).await.unwrap();
        let mut outside_window = sample_record(2_000);
        outside_window.upstream_name = "server-5".into();
        store.record_call(outside_window).await.unwrap();
        let query = UsageMetricsQuery {
            since_unix: Some(900),
            until_unix: Some(1_100),
            bucket_count: 999,
            ..Default::default()
        };
        let light = store.metrics(query.clone()).await.unwrap();
        assert!(light.upstream_timeseries.is_none());
        let detailed = store
            .metrics(UsageMetricsQuery {
                include_upstream_timeseries: true,
                ..query.clone()
            })
            .await
            .unwrap();
        let series = detailed.upstream_timeseries.unwrap();
        assert_eq!(series.len(), 4);
        assert!(
            series
                .values()
                .all(|buckets| buckets.len() == MAX_METRICS_BUCKETS)
        );
        assert_eq!(detailed.timeseries, light.timeseries);
        let scoped = store
            .metrics(UsageMetricsQuery {
                include_upstream_timeseries: true,
                allowed_upstreams: Some(vec!["server-5".into()]),
                actor: Some("unattributed".into()),
                ..query
            })
            .await
            .unwrap();
        let scoped_series = scoped.upstream_timeseries.unwrap();
        assert_eq!(scoped_series.len(), 1);
        assert_eq!(
            scoped_series["server-5"]
                .iter()
                .map(|bucket| bucket.calls)
                .sum::<i64>(),
            1
        );
        assert_eq!(scoped.total_calls, 1);
    }

    #[tokio::test]
    async fn metrics_aggregates_totals_and_top_tools() {
        use super::super::query::UsageMetricsQuery;

        let dir = tempfile::tempdir().unwrap();
        let store = UsageStore::open(dir.path().join("usage.db")).await.unwrap();

        let mut ok = sample_record(1_000);
        ok.tool_name = "search_repos".to_string();
        store.record_call(ok.clone()).await.unwrap();
        store.record_call(ok).await.unwrap();

        let mut failed = sample_record(1_001);
        failed.outcome = "timeout".to_string();
        failed.tool_name = "search_repos".to_string();
        store.record_call(failed).await.unwrap();

        let mut discovery = sample_record(1_002);
        discovery.tool_name.clear();
        discovery.capability = "resources".to_string();
        discovery.operation = "resources.list".to_string();
        // Slow enough to top the latency ranking if plumbing were ranked.
        discovery.elapsed_ms = 5_000;
        store.record_call(discovery).await.unwrap();

        let metrics = store
            .metrics(UsageMetricsQuery {
                since_unix: None,
                until_unix: None,
                upstream: None,
                allowed_upstreams: None,
                ..Default::default()
            })
            .await
            .unwrap();

        assert_eq!(metrics.total_calls, 4);
        assert_eq!(metrics.error_calls, 1);
        assert_eq!(metrics.top_tools.len(), 1);
        assert_eq!(metrics.top_tools[0].tool, "search_repos");
        assert_eq!(metrics.top_tools[0].calls, 3);
        assert_eq!(metrics.least_tools.len(), 1);
        assert_eq!(metrics.least_tools[0].tool, "search_repos");
        assert_eq!(metrics.slowest_tools.len(), 1);
        assert_eq!(metrics.slowest_tools[0].tool, "search_repos");
        assert_eq!(metrics.distinct_tools, 1);
        assert_eq!(
            metrics.upstreams.iter().map(|row| row.calls).sum::<i64>(),
            4,
            "discovery records stay in the upstream totals"
        );
    }

    #[tokio::test]
    async fn metrics_actor_populations_are_exact_while_rankings_stay_bounded() {
        use super::super::query::{TOP_N, UsageMetricsQuery};

        let dir = tempfile::tempdir().unwrap();
        let store = UsageStore::open(dir.path().join("usage.db")).await.unwrap();

        for index in 0..(TOP_N + 2) {
            let actor = format!("sub:client-{index:02}");
            let mut record = sample_record(1_000 + index as i64);
            record.actor = actor.clone();
            record.attribution = Some(labby_runtime::usage_actor::UsageAttribution::inbound(
                Some(actor),
                "mcp",
                Some(("Codex CLI", "1.0")),
            ));
            store.record_call(record).await.unwrap();
        }

        let mut agent = sample_record(2_000);
        agent.actor = "sub:agent-owner".into();
        agent.attribution = Some(labby_runtime::usage_actor::UsageAttribution {
            inbound_actor: Some(agent.actor.clone()),
            actor_kind: Some("agent".into()),
            surface: Some("task".into()),
            agent_id: Some("daily-review".into()),
            ..Default::default()
        });
        store.record_call(agent).await.unwrap();

        let mut legacy = sample_record(2_001);
        legacy.actor = "legacy-oauth-tag".into();
        store.record_call(legacy).await.unwrap();

        let metrics = store.metrics(UsageMetricsQuery::default()).await.unwrap();

        assert_eq!(metrics.distinct_actors, 14);
        assert_eq!(
            metrics.actor_populations,
            std::collections::BTreeMap::from([
                ("agent".into(), 1),
                ("client".into(), 12),
                ("subject".into(), 13),
                ("unknown".into(), 1),
            ])
        );
        let ranked = |kind: &str| {
            metrics
                .top_actors
                .iter()
                .filter(|row| {
                    row.attribution
                        .as_ref()
                        .and_then(|value| value.actor_kind.as_deref())
                        .unwrap_or("unknown")
                        == kind
                })
                .count()
        };
        assert_eq!(ranked("client"), TOP_N);
        assert_eq!(ranked("subject"), TOP_N);
        assert_eq!(ranked("agent"), 1);
        assert_eq!(ranked("unknown"), 1);
    }

    #[tokio::test]
    async fn attribution_filters_isolate_same_principal_anonymous_clients_and_agents() {
        use super::super::query::{UsageCallsQuery, UsageMetricsQuery};

        let dir = tempfile::tempdir().unwrap();
        let store = UsageStore::open(dir.path().join("usage.db")).await.unwrap();
        let rows = [
            (
                "sub:shared",
                labby_runtime::usage_actor::UsageAttribution::inbound(
                    Some("sub:shared".into()),
                    "mcp",
                    Some(("Codex CLI", "1.0")),
                ),
            ),
            (
                "sub:shared",
                labby_runtime::usage_actor::UsageAttribution::inbound(
                    Some("sub:shared".into()),
                    "mcp",
                    Some(("Codex CLI", "2.0")),
                ),
            ),
            (
                "sub:shared",
                labby_runtime::usage_actor::UsageAttribution::inbound(
                    Some("sub:shared".into()),
                    "mcp",
                    Some(("Claude Code", "1.0")),
                ),
            ),
            (
                "unattributed",
                labby_runtime::usage_actor::UsageAttribution::inbound(
                    None,
                    "mcp",
                    Some(("Codex CLI", "1.0")),
                ),
            ),
            (
                "unattributed",
                labby_runtime::usage_actor::UsageAttribution::inbound(
                    None,
                    "mcp",
                    Some(("Claude Code", "1.0")),
                ),
            ),
            (
                "sub:shared",
                labby_runtime::usage_actor::UsageAttribution {
                    inbound_actor: Some("sub:shared".into()),
                    actor_kind: Some("agent".into()),
                    surface: Some("task".into()),
                    agent_id: Some("review-agent".into()),
                    ..Default::default()
                },
            ),
            (
                "sub:shared",
                labby_runtime::usage_actor::UsageAttribution {
                    inbound_actor: Some("sub:shared".into()),
                    actor_kind: Some("agent".into()),
                    surface: Some("task".into()),
                    agent_id: Some("build-agent".into()),
                    ..Default::default()
                },
            ),
        ];
        for (index, (actor, attribution)) in rows.into_iter().enumerate() {
            let mut record = sample_record(1_000 + index as i64);
            record.actor = actor.into();
            record.attribution = Some(attribution);
            store.record_call(record).await.unwrap();
        }

        let client_metrics = store
            .metrics(UsageMetricsQuery {
                actor: Some("sub:shared".into()),
                client_name: Some("Codex CLI".into()),
                client_version: Some("2.0".into()),
                ..Default::default()
            })
            .await
            .unwrap();
        assert_eq!(client_metrics.window_total_calls, 7);
        assert_eq!(client_metrics.total_calls, 1);

        let (anonymous, anonymous_total, _) = store
            .list_calls(UsageCallsQuery {
                actor: Some("unattributed".into()),
                client_name: Some("Claude Code".into()),
                client_version: Some("1.0".into()),
                include_total: true,
                limit: 10,
                ..Default::default()
            })
            .await
            .unwrap();
        assert_eq!(anonymous_total, Some(1));
        assert_eq!(anonymous.len(), 1);
        assert_eq!(
            anonymous[0]
                .attribution
                .as_ref()
                .and_then(|value| value.client_name.as_deref()),
            Some("Claude Code")
        );

        let agent_metrics = store
            .metrics(UsageMetricsQuery {
                actor: Some("sub:shared".into()),
                agent_id: Some("review-agent".into()),
                ..Default::default()
            })
            .await
            .unwrap();
        assert_eq!(agent_metrics.total_calls, 1);
        assert_eq!(
            agent_metrics.top_actors[0]
                .attribution
                .as_ref()
                .and_then(|value| value.agent_id.as_deref()),
            Some("review-agent")
        );
    }

    #[tokio::test]
    async fn metrics_timeseries_returns_bounded_reconciled_outcome_categories() {
        use super::super::query::UsageMetricsQuery;

        let dir = tempfile::tempdir().unwrap();
        let store = UsageStore::open(dir.path().join("usage.db")).await.unwrap();
        for (index, outcome) in [
            "ok",
            "upstream_error",
            "timeout",
            "connect_timeout",
            "response_too_large",
            "connect_error",
            "future_unrecognized_kind",
        ]
        .into_iter()
        .enumerate()
        {
            let mut record = sample_record(1_000 + index as i64);
            record.outcome = outcome.to_string();
            store.record_call(record).await.unwrap();
        }

        let metrics = store
            .metrics(UsageMetricsQuery {
                since_unix: Some(900),
                until_unix: Some(1_100),
                bucket_count: 1,
                ..Default::default()
            })
            .await
            .unwrap();

        assert_eq!(metrics.timeseries.len(), 1);
        let bucket = &metrics.timeseries[0];
        assert_eq!(bucket.calls, 7);
        assert_eq!(bucket.failed, 6);
        assert_eq!(
            bucket.outcomes,
            vec![
                super::super::query::UsageOutcomeCount {
                    kind: "connection_failed".into(),
                    calls: 1,
                },
                super::super::query::UsageOutcomeCount {
                    kind: "response_too_large".into(),
                    calls: 1,
                },
                super::super::query::UsageOutcomeCount {
                    kind: "succeeded".into(),
                    calls: 1,
                },
                super::super::query::UsageOutcomeCount {
                    kind: "timeout".into(),
                    calls: 2,
                },
                super::super::query::UsageOutcomeCount {
                    kind: "unknown".into(),
                    calls: 1,
                },
                super::super::query::UsageOutcomeCount {
                    kind: "upstream_error".into(),
                    calls: 1,
                },
            ]
        );
        assert_eq!(
            bucket
                .outcomes
                .iter()
                .map(|outcome| outcome.calls)
                .sum::<i64>(),
            bucket.calls
        );
    }

    #[tokio::test]
    async fn metrics_timeseries_handles_extreme_i64_windows_without_overflow() {
        use super::super::query::{MAX_METRICS_BUCKETS, UsageMetricsQuery};

        let dir = tempfile::tempdir().unwrap();
        let store = UsageStore::open(dir.path().join("usage.db")).await.unwrap();
        let metrics = store
            .metrics(UsageMetricsQuery {
                since_unix: Some(i64::MIN),
                until_unix: Some(i64::MAX),
                bucket_count: MAX_METRICS_BUCKETS,
                ..Default::default()
            })
            .await
            .unwrap();

        assert_eq!(metrics.timeseries.len(), MAX_METRICS_BUCKETS);
        assert_eq!(metrics.timeseries.first().unwrap().ts_unix, i64::MIN);
        assert!(
            metrics
                .timeseries
                .windows(2)
                .all(|pair| pair[0].ts_unix <= pair[1].ts_unix)
        );
    }

    #[tokio::test]
    async fn metrics_upstreams_report_average_elapsed_ms() {
        use super::super::query::UsageMetricsQuery;

        let dir = tempfile::tempdir().unwrap();
        let store = UsageStore::open(dir.path().join("usage.db")).await.unwrap();
        for (ts, upstream, elapsed) in [
            (1_000, "github", 100),
            (1_001, "github", 300),
            (1_002, "linear", 50),
        ] {
            let mut record = sample_record(ts);
            record.upstream_name = upstream.to_string();
            record.elapsed_ms = elapsed;
            store.record_call(record).await.unwrap();
        }

        let metrics = store.metrics(UsageMetricsQuery::default()).await.unwrap();
        let github = metrics
            .upstreams
            .iter()
            .find(|u| u.upstream == "github")
            .unwrap();
        let linear = metrics
            .upstreams
            .iter()
            .find(|u| u.upstream == "linear")
            .unwrap();
        assert_eq!(github.calls, 2);
        assert!((github.avg_elapsed_ms - 200.0).abs() < f64::EPSILON);
        assert!((linear.avg_elapsed_ms - 50.0).abs() < f64::EPSILON);
    }

    #[tokio::test]
    async fn metrics_upstreams_report_median_elapsed_ms() {
        use super::super::query::UsageMetricsQuery;

        let dir = tempfile::tempdir().unwrap();
        let store = UsageStore::open(dir.path().join("usage.db")).await.unwrap();
        for (ts, upstream, elapsed) in [
            (1_000, "github", 1_000),
            (1_001, "github", 10),
            (1_002, "github", 30),
            (1_003, "github", 20),
            (1_004, "linear", 50),
        ] {
            let mut record = sample_record(ts);
            record.upstream_name = upstream.to_string();
            record.elapsed_ms = elapsed;
            store.record_call(record).await.unwrap();
        }

        let metrics = store.metrics(UsageMetricsQuery::default()).await.unwrap();
        let github = metrics
            .upstreams
            .iter()
            .find(|u| u.upstream == "github")
            .unwrap();
        let linear = metrics
            .upstreams
            .iter()
            .find(|u| u.upstream == "linear")
            .unwrap();
        // Same nearest-rank rule as the window-wide p50: ceil(n * 0.5).
        assert_eq!(github.p50_elapsed_ms, 20);
        assert_eq!(linear.p50_elapsed_ms, 50);
    }

    fn edge_record(
        ts: i64,
        upstream: &str,
        origin: &str,
        elapsed: i64,
        outcome: &str,
    ) -> UpstreamCallRecord {
        let mut record = sample_record(ts);
        record.upstream_name = upstream.to_string();
        record.elapsed_ms = elapsed;
        record.outcome = outcome.to_string();
        record.attribution = Some(labby_runtime::usage_actor::UsageAttribution {
            inbound_actor: Some("sub:a".into()),
            client_name: Some("claude-code".into()),
            client_version: Some("2.1".into()),
            network_origin: Some(origin.into()),
            ..Default::default()
        });
        record
    }

    #[tokio::test]
    async fn client_edges_are_opt_in() {
        use super::super::query::UsageMetricsQuery;
        let dir = tempfile::tempdir().unwrap();
        let store = UsageStore::open(dir.path().join("usage.db")).await.unwrap();
        store
            .record_call(edge_record(1_000, "github", "100.64.0.7", 10, "ok"))
            .await
            .unwrap();
        let metrics = store.metrics(UsageMetricsQuery::default()).await.unwrap();
        assert_eq!(metrics.client_edges, None);
    }

    #[tokio::test]
    async fn client_edges_group_by_client_origin_and_upstream() {
        use super::super::query::UsageMetricsQuery;
        let dir = tempfile::tempdir().unwrap();
        let store = UsageStore::open(dir.path().join("usage.db")).await.unwrap();
        for record in [
            edge_record(1_000, "github", "100.64.0.7", 100, "ok"),
            edge_record(1_001, "github", "100.64.0.7", 300, "timeout"),
            edge_record(1_002, "github", "100.64.0.8", 50, "ok"),
        ] {
            store.record_call(record).await.unwrap();
        }
        let metrics = store
            .metrics(UsageMetricsQuery {
                include_client_edges: true,
                ..Default::default()
            })
            .await
            .unwrap();
        let (edges, truncated) = metrics.client_edges.unwrap();
        assert!(!truncated);
        assert_eq!(edges.len(), 2);
        let first = &edges[0];
        assert_eq!(first.network_origin.as_deref(), Some("100.64.0.7"));
        assert_eq!(first.client_name.as_deref(), Some("claude-code"));
        assert_eq!(first.inbound_actor.as_deref(), Some("sub:a"));
        assert_eq!(first.upstream, "github");
        assert_eq!((first.calls, first.failed), (2, 1));
        assert!((first.avg_elapsed_ms - 200.0).abs() < f64::EPSILON);
        assert_eq!(edges[1].network_origin.as_deref(), Some("100.64.0.8"));
    }

    #[tokio::test]
    async fn client_edges_respect_allowed_upstreams_scope() {
        use super::super::query::UsageMetricsQuery;
        let dir = tempfile::tempdir().unwrap();
        let store = UsageStore::open(dir.path().join("usage.db")).await.unwrap();
        store
            .record_call(edge_record(1_000, "github", "100.64.0.7", 10, "ok"))
            .await
            .unwrap();
        store
            .record_call(edge_record(1_001, "linear", "100.64.0.7", 10, "ok"))
            .await
            .unwrap();
        let metrics = store
            .metrics(UsageMetricsQuery {
                include_client_edges: true,
                allowed_upstreams: Some(vec!["github".to_string()]),
                ..Default::default()
            })
            .await
            .unwrap();
        let (edges, _) = metrics.client_edges.unwrap();
        assert_eq!(edges.len(), 1);
        assert_eq!(edges[0].upstream, "github");
    }

    #[tokio::test]
    async fn client_edges_truncate_at_the_row_cap() {
        use super::super::query::{MAX_CLIENT_EDGES, UsageMetricsQuery};
        let dir = tempfile::tempdir().unwrap();
        let store = UsageStore::open(dir.path().join("usage.db")).await.unwrap();
        for index in 0..=MAX_CLIENT_EDGES {
            let upstream = format!("server-{index}");
            store
                .record_call(edge_record(
                    1_000 + index as i64,
                    &upstream,
                    "100.64.0.7",
                    10,
                    "ok",
                ))
                .await
                .unwrap();
        }
        let metrics = store
            .metrics(UsageMetricsQuery {
                include_client_edges: true,
                ..Default::default()
            })
            .await
            .unwrap();
        let (edges, truncated) = metrics.client_edges.unwrap();
        assert!(truncated);
        assert_eq!(edges.len(), MAX_CLIENT_EDGES);
    }

    #[tokio::test]
    async fn metrics_respects_allowed_upstreams_scope() {
        use super::super::query::UsageMetricsQuery;

        let dir = tempfile::tempdir().unwrap();
        let store = UsageStore::open(dir.path().join("usage.db")).await.unwrap();

        let mut github = sample_record(1_000);
        github.upstream_name = "github".to_string();
        store.record_call(github).await.unwrap();

        let mut gateway_alpha = sample_record(1_001);
        gateway_alpha.upstream_name = "gateway-alpha".to_string();
        store.record_call(gateway_alpha).await.unwrap();

        let metrics = store
            .metrics(UsageMetricsQuery {
                since_unix: None,
                until_unix: None,
                upstream: None,
                allowed_upstreams: Some(vec!["github".to_string()]),
                ..Default::default()
            })
            .await
            .unwrap();

        assert_eq!(metrics.total_calls, 1);
        assert_eq!(metrics.top_tools.len(), 1);
        assert_eq!(metrics.top_tools[0].upstream, "github");
    }

    #[tokio::test]
    async fn metrics_timeseries_covers_full_window_when_raw_page_is_capped() {
        use super::super::query::{UsageCallsQuery, UsageMetricsQuery};

        let dir = tempfile::tempdir().unwrap();
        let store = UsageStore::open(dir.path().join("usage.db")).await.unwrap();
        store
            .with_conn(|conn| {
                conn.execute_batch("BEGIN IMMEDIATE").map_err(super::sqlite_error)?;
                for index in 0..500 {
                    conn.execute(
                        "INSERT INTO upstream_calls (ts_unix, upstream_name, tool_name, actor, outcome, elapsed_ms) VALUES (1800, 'github', 'search', 'agent', ?1, 100)",
                        [if index < 100 { "timeout" } else { "ok" }],
                    )
                    .map_err(super::sqlite_error)?;
                }
                for _ in 0..1_200 {
                    conn.execute(
                        "INSERT INTO upstream_calls (ts_unix, upstream_name, tool_name, actor, outcome, elapsed_ms) VALUES (84600, 'github', 'search', 'agent', 'ok', 10)",
                        [],
                    )
                    .map_err(super::sqlite_error)?;
                }
                conn.execute_batch("COMMIT").map_err(super::sqlite_error)?;
                Ok(())
            })
            .await
            .unwrap();

        let metrics = store
            .metrics(UsageMetricsQuery {
                since_unix: Some(0),
                until_unix: Some(86_400),
                bucket_count: 24,
                include_facets: true,
                ..Default::default()
            })
            .await
            .unwrap();
        let (page, total, cursor) = store
            .list_calls(UsageCallsQuery {
                since_unix: Some(0),
                until_unix: Some(86_400),
                limit: 1_000,
                include_total: true,
                ..Default::default()
            })
            .await
            .unwrap();

        assert_eq!(page.len(), 1_000);
        assert_eq!(total, Some(1_700));
        assert!(cursor.is_some());
        assert_eq!(metrics.window_total_calls, 1_700);
        assert_eq!(metrics.total_calls, 1_700);
        assert_eq!(metrics.error_calls, 100);
        assert_eq!(metrics.timeseries.len(), 24);
        assert_eq!(metrics.timeseries[0].calls, 500);
        assert_eq!(metrics.timeseries[0].failed, 100);
        assert_eq!(metrics.timeseries[23].calls, 1_200);
        assert_eq!(metrics.p50_elapsed_ms, 10);
        assert_eq!(metrics.p95_elapsed_ms, 100);
        assert_eq!(metrics.peak_per_min, 1_200);
        assert_eq!(metrics.errors[0].kind, "timeout");
        assert_eq!(metrics.errors[0].calls, 100);
        assert_eq!(metrics.facets.tools.len(), 1);
        assert_eq!(metrics.facets.capabilities, vec!["tools"]);
        assert_eq!(metrics.facets.operations, vec!["tool.call"]);
        assert_eq!(metrics.facets.subject_scopes, vec![false]);
        assert_eq!(metrics.facets.actors, vec!["agent"]);
    }

    #[tokio::test]
    async fn dimensional_filters_facets_and_slowest_identity_are_exact() {
        use super::super::query::{UsageCallsQuery, UsageMetricsQuery};

        let dir = tempfile::tempdir().unwrap();
        let store = UsageStore::open(dir.path().join("usage.db")).await.unwrap();
        let mut shared = sample_record(1_000);
        shared.elapsed_ms = 10;
        store.record_call(shared).await.unwrap();
        let mut subject = sample_record(1_001);
        subject.capability = "resources".to_string();
        subject.operation = "resource.read".to_string();
        subject.subject_scoped = true;
        subject.elapsed_ms = 80;
        store.record_call(subject).await.unwrap();

        let metrics = store
            .metrics(UsageMetricsQuery {
                capability: Some("resources".to_string()),
                operation: Some("resource.read".to_string()),
                subject_scoped: Some(true),
                include_facets: true,
                ..Default::default()
            })
            .await
            .unwrap();
        assert_eq!(metrics.window_total_calls, 2);
        assert_eq!(metrics.total_calls, 1);
        assert_eq!(metrics.facets.capabilities, vec!["resources", "tools"]);
        assert_eq!(
            metrics.facets.operations,
            vec!["resource.read", "tool.call"]
        );
        assert_eq!(metrics.facets.subject_scopes, vec![false, true]);
        assert_eq!(metrics.slowest_tools[0].capability, "resources");
        assert_eq!(metrics.slowest_tools[0].operation, "resource.read");
        assert!(metrics.slowest_tools[0].subject_scoped);

        let (calls, total, _) = store
            .list_calls(UsageCallsQuery {
                capability: Some("resources".to_string()),
                operation: Some("resource.read".to_string()),
                subject_scoped: Some(true),
                include_total: true,
                limit: 10,
                ..Default::default()
            })
            .await
            .unwrap();
        assert_eq!(total, Some(1));
        assert_eq!(calls.len(), 1);
        assert!(calls[0].subject_scoped);
    }

    #[tokio::test]
    async fn metrics_window_total_and_facets_ignore_operator_filters() {
        use super::super::query::UsageMetricsQuery;

        let dir = tempfile::tempdir().unwrap();
        let store = UsageStore::open(dir.path().join("usage.db")).await.unwrap();

        let mut github_one = sample_record(1_000);
        github_one.actor = "alice".to_string();
        store.record_call(github_one).await.unwrap();

        let mut github_two = sample_record(1_001);
        github_two.actor = "bob".to_string();
        store.record_call(github_two).await.unwrap();

        let mut gitlab = sample_record(1_002);
        gitlab.upstream_name = "gitlab".to_string();
        gitlab.tool_name = "issues".to_string();
        gitlab.actor = "carol".to_string();
        store.record_call(gitlab).await.unwrap();

        let metrics = store
            .metrics(UsageMetricsQuery {
                upstream: Some("github".to_string()),
                include_facets: true,
                ..Default::default()
            })
            .await
            .unwrap();

        assert_eq!(metrics.total_calls, 2);
        assert_eq!(metrics.window_total_calls, 3);
        assert_eq!(metrics.facets.upstreams, vec!["github", "gitlab"]);
        assert_eq!(metrics.facets.actors, vec!["alice", "bob", "carol"]);
    }

    #[tokio::test]
    async fn metrics_rejects_incomplete_facet_inventory() {
        use super::super::query::UsageMetricsQuery;

        let dir = tempfile::tempdir().unwrap();
        let store = UsageStore::open(dir.path().join("usage.db")).await.unwrap();
        store
            .with_conn(|conn| {
                conn.execute_batch(&format!(
                    "WITH RECURSIVE seq(value) AS (
                        VALUES(0)
                        UNION ALL SELECT value + 1 FROM seq
                        WHERE value < {}
                     )
                     INSERT INTO upstream_calls (
                        ts_unix, upstream_name, tool_name, actor, outcome, elapsed_ms
                     )
                     SELECT 1000, 'github', 'search', printf('actor-%04d', value), 'ok', 1
                     FROM seq;",
                    super::super::query::MAX_METRICS_FACETS
                ))
                .map_err(super::sqlite_error)?;
                Ok(())
            })
            .await
            .unwrap();

        let error = store
            .metrics(UsageMetricsQuery {
                include_facets: true,
                ..Default::default()
            })
            .await
            .unwrap_err();
        assert_eq!(error.kind(), "invalid_param");
        assert!(error.to_string().contains("actors facet exceeds"));
    }

    #[tokio::test]
    async fn metrics_and_calls_apply_exact_server_side_filters() {
        use super::super::query::{UsageCallsQuery, UsageMetricsQuery};

        let dir = tempfile::tempdir().unwrap();
        let store = UsageStore::open(dir.path().join("usage.db")).await.unwrap();

        let mut first = sample_record(1_000);
        first.actor = "alice".to_string();
        store.record_call(first).await.unwrap();

        let mut second = sample_record(1_001);
        second.actor = "bob".to_string();
        second.outcome = "timeout".to_string();
        store.record_call(second).await.unwrap();

        let mut third = sample_record(1_002);
        third.upstream_name = "gitlab".to_string();
        third.tool_name = "issues".to_string();
        third.actor = "bob".to_string();
        store.record_call(third).await.unwrap();

        let metrics = store
            .metrics(UsageMetricsQuery {
                tool: Some("github::search_repos".to_string()),
                actor: Some("bob".to_string()),
                outcome: Some("failed".to_string()),
                search: Some("timeout".to_string()),
                include_facets: true,
                ..Default::default()
            })
            .await
            .unwrap();
        let (rows, total, _) = store
            .list_calls(UsageCallsQuery {
                tool: Some("github::search_repos".to_string()),
                actor: Some("bob".to_string()),
                outcome: Some("failed".to_string()),
                search: Some("timeout".to_string()),
                limit: 50,
                include_total: true,
                ..Default::default()
            })
            .await
            .unwrap();

        assert_eq!(metrics.window_total_calls, 3);
        assert_eq!(metrics.total_calls, 1);
        assert_eq!(metrics.error_calls, 1);
        assert_eq!(rows.len(), 1);
        assert_eq!(total, Some(1));
        assert_eq!(rows[0].actor, "bob");
        assert_eq!(rows[0].outcome, "timeout");
        assert_eq!(metrics.facets.tools.len(), 2);
        assert_eq!(metrics.facets.actors, vec!["alice", "bob"]);
    }

    #[tokio::test]
    async fn usage_search_treats_sql_wildcards_as_literals() {
        use super::super::query::UsageMetricsQuery;

        let dir = tempfile::tempdir().unwrap();
        let store = UsageStore::open(dir.path().join("usage.db")).await.unwrap();
        for (ts, tool) in [
            (1_000, "literal%target"),
            (1_001, "literalXtarget"),
            (1_002, "literal_target"),
            (1_003, "literalYtarget"),
        ] {
            let mut record = sample_record(ts);
            record.tool_name = tool.to_string();
            store.record_call(record).await.unwrap();
        }

        let percent = store
            .metrics(UsageMetricsQuery {
                search: Some("%".to_string()),
                ..Default::default()
            })
            .await
            .unwrap();
        let underscore = store
            .metrics(UsageMetricsQuery {
                search: Some("_".to_string()),
                ..Default::default()
            })
            .await
            .unwrap();

        assert_eq!(percent.total_calls, 1);
        assert_eq!(percent.top_tools[0].tool, "literal%target");
        assert_eq!(underscore.total_calls, 1);
        assert_eq!(underscore.top_tools[0].tool, "literal_target");
    }

    #[test]
    fn tool_filter_preserves_delimiter_bearing_upstream_names() {
        let (clause, bind) = super::usage_where_clause(
            &None,
            &None,
            &None,
            &Some("labby::github-chat::search_repos".to_string()),
            &None,
            &None,
            &None,
            &None,
            &None,
            &None,
            &None,
            &None,
            &None,
            &None,
        );
        assert_eq!(clause, "WHERE (upstream_name || '::' || tool_name) = ?1");
        assert_eq!(bind.len(), 1);
    }

    /// Opt-in production-shaped evidence harness. It stays ignored in ordinary
    /// CI because seeding 240k rows is intentionally larger than a unit test.
    #[tokio::test]
    #[ignore = "run explicitly to capture production-shaped usage query evidence"]
    async fn benchmark_production_shaped_dimensional_queries() {
        use super::super::query::UsageMetricsQuery;
        use std::time::Instant;

        let dir = tempfile::tempdir().unwrap();
        let store = UsageStore::open(dir.path().join("usage.db")).await.unwrap();
        store
            .with_conn(|conn| {
                let tx = conn.unchecked_transaction().map_err(super::sqlite_error)?;
                {
                    let mut insert = tx
                        .prepare("INSERT INTO upstream_calls (ts_unix, upstream_name, tool_name, capability, operation, subject_scoped, actor, outcome, elapsed_ms) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)")
                        .map_err(super::sqlite_error)?;
                    for index in 0..240_000_i64 {
                        let capability = if index % 5 == 0 { "resources" } else { "tools" };
                        let operation = if index % 5 == 0 { "resource.read" } else { "tool.call" };
                        insert
                            .execute(rusqlite::params![
                                2_000_000_000_i64 - (index % 604_800),
                                format!("upstream-{}", index % 12),
                                format!("target-{}", index % 80),
                                capability,
                                operation,
                                index % 7 == 0,
                                format!("actor-{}", index % 30),
                                if index % 19 == 0 { "timeout" } else { "ok" },
                                5 + index % 500,
                            ])
                            .map_err(super::sqlite_error)?;
                    }
                }
                tx.commit().map_err(super::sqlite_error)
            })
            .await
            .unwrap();

        for (label, query) in [
            (
                "24h capability",
                UsageMetricsQuery {
                    since_unix: Some(1_999_913_600),
                    capability: Some("resources".into()),
                    ..Default::default()
                },
            ),
            (
                "7d operation+subject",
                UsageMetricsQuery {
                    since_unix: Some(1_999_395_200),
                    operation: Some("tool.call".into()),
                    subject_scoped: Some(true),
                    ..Default::default()
                },
            ),
        ] {
            let started = Instant::now();
            let metrics = store.metrics(query).await.unwrap();
            eprintln!(
                "{label}: {:?}, {} rows",
                started.elapsed(),
                metrics.total_calls
            );
        }

        store
            .with_conn(|conn| {
                for (sql, expected_index) in [
                    ("EXPLAIN QUERY PLAN SELECT COUNT(*) FROM upstream_calls WHERE capability = 'resources' AND ts_unix >= 1999913600", "idx_upstream_calls_capability_ts"),
                    ("EXPLAIN QUERY PLAN SELECT COUNT(*) FROM upstream_calls WHERE operation = 'tool.call' AND ts_unix >= 1999395200", "idx_upstream_calls_operation_ts"),
                    ("EXPLAIN QUERY PLAN SELECT COUNT(*) FROM upstream_calls WHERE subject_scoped = 1 AND ts_unix >= 1999395200", "idx_upstream_calls_subject_scoped_ts"),
                ] {
                    let detail: String = conn.query_row(sql, [], |row| row.get(3)).map_err(super::sqlite_error)?;
                    eprintln!("plan: {detail}");
                    assert!(detail.contains(expected_index), "{detail}");
                }
                Ok(())
            })
            .await
            .unwrap();
    }

    #[test]
    fn aggregate_limits_accept_boundary_and_reject_overflow() {
        assert!(
            super::ensure_metrics_row_limit(
                "query",
                super::super::query::MAX_METRICS_MATCHING_ROWS
            )
            .is_ok()
        );
        assert!(
            super::ensure_metrics_row_limit(
                "query",
                super::super::query::MAX_METRICS_MATCHING_ROWS + 1
            )
            .is_err()
        );
        assert!(
            super::ensure_facet_limit("actors", super::super::query::MAX_METRICS_FACETS as usize)
                .is_ok()
        );
        assert!(
            super::ensure_facet_limit(
                "actors",
                super::super::query::MAX_METRICS_FACETS as usize + 1
            )
            .is_err()
        );
    }

    #[tokio::test]
    async fn metrics_iana_timezone_handles_dst_fall_back_exactly() {
        use super::super::query::UsageMetricsQuery;

        let dir = tempfile::tempdir().unwrap();
        let store = UsageStore::open(dir.path().join("usage.db")).await.unwrap();
        for ts in [1_793_511_000, 1_793_514_600, 1_793_518_200] {
            store.record_call(sample_record(ts)).await.unwrap();
        }

        let metrics = store
            .metrics(UsageMetricsQuery {
                since_unix: Some(1_793_510_000),
                until_unix: Some(1_793_519_000),
                timezone: Some("America/New_York".to_string()),
                // A fixed -04:00 offset would incorrectly put the second call
                // in hour 2 after the DST fold; the IANA zone must override it.
                timezone_offset_minutes: -240,
                ..Default::default()
            })
            .await
            .unwrap();

        assert_eq!(metrics.hourly[1].calls, 2);
        assert_eq!(metrics.hourly[2].calls, 1);
        assert_eq!(
            metrics
                .hourly
                .iter()
                .map(|bucket| bucket.calls)
                .sum::<i64>(),
            3
        );
    }

    #[tokio::test]
    async fn metrics_rejects_invalid_iana_timezone() {
        use super::super::query::UsageMetricsQuery;

        let dir = tempfile::tempdir().unwrap();
        let store = UsageStore::open(dir.path().join("usage.db")).await.unwrap();
        store.record_call(sample_record(1_000)).await.unwrap();

        let error = store
            .metrics(UsageMetricsQuery {
                timezone: Some("Mars/Olympus_Mons".to_string()),
                ..Default::default()
            })
            .await
            .expect_err("unknown IANA timezone must fail closed");
        assert_eq!(error.kind(), "invalid_param");
    }

    #[tokio::test]
    async fn list_calls_uses_stable_keyset_cursor_and_optional_total() {
        use super::super::query::UsageCallsQuery;

        let dir = tempfile::tempdir().unwrap();
        let store = UsageStore::open(dir.path().join("usage.db")).await.unwrap();

        for ts in 0..5 {
            store.record_call(sample_record(ts)).await.unwrap();
        }

        let (page, total, cursor) = store
            .list_calls(UsageCallsQuery {
                since_unix: None,
                until_unix: None,
                upstream: None,
                allowed_upstreams: None,
                limit: 2,
                cursor: None,
                include_total: true,
                ..Default::default()
            })
            .await
            .unwrap();

        assert_eq!(page.len(), 2);
        assert_eq!(total, Some(5));
        let cursor = cursor.expect("next cursor");
        // Newest first.
        assert_eq!(page[0].ts_unix, 4);

        let (next, total, next_cursor) = store
            .list_calls(UsageCallsQuery {
                since_unix: None,
                until_unix: None,
                upstream: None,
                allowed_upstreams: None,
                limit: 2,
                cursor: Some(cursor),
                include_total: false,
                ..Default::default()
            })
            .await
            .unwrap();
        assert_eq!(
            total, None,
            "deep pages must skip a full recount by default"
        );
        assert_eq!(
            next.iter().map(|row| row.ts_unix).collect::<Vec<_>>(),
            vec![2, 1]
        );
        assert!(next_cursor.is_some());
    }

    #[tokio::test]
    async fn ingestion_watermark_tracks_insert_order_without_changing_call_pages() {
        use super::super::query::UsageCallsQuery;

        let dir = tempfile::tempdir().unwrap();
        let store = UsageStore::open(dir.path().join("usage.db")).await.unwrap();
        let head = || UsageCallsQuery {
            limit: 1,
            include_total: false,
            ..Default::default()
        };

        let (rows, total, cursor, marker) = store
            .list_calls_with_ingestion_watermark(head())
            .await
            .unwrap();
        assert_eq!(
            rows,
            Vec::<crate::usage::query::UpstreamCallRecordView>::new()
        );
        assert_eq!(total, None);
        assert_eq!(cursor, None);
        assert_eq!(marker, Some(None));

        store.record_call(sample_record(100)).await.unwrap();
        let (first, _, _, first_marker) = store
            .list_calls_with_ingestion_watermark(head())
            .await
            .unwrap();
        assert_eq!(first[0].ts_unix, 100);
        assert_eq!(first_marker, Some(Some(first[0].id)));

        store.record_call(sample_record(99)).await.unwrap();
        let (older_insert, _, _, older_marker) = store
            .list_calls_with_ingestion_watermark(head())
            .await
            .unwrap();
        assert_eq!(older_insert[0].id, first[0].id);
        assert_eq!(older_marker, Some(Some(first[0].id + 1)));

        store.record_call(sample_record(100)).await.unwrap();
        let (same_second, _, _, same_second_marker) = store
            .list_calls_with_ingestion_watermark(head())
            .await
            .unwrap();
        assert_eq!(same_second[0].ts_unix, 100);
        assert_eq!(
            same_second_marker,
            Some(Some(older_marker.unwrap().unwrap() + 1))
        );
        assert_eq!(same_second[0].id, same_second_marker.unwrap().unwrap());

        let (page, total, cursor, marker) = store
            .list_calls_with_ingestion_watermark(UsageCallsQuery {
                limit: 2,
                include_total: true,
                ..Default::default()
            })
            .await
            .unwrap();
        assert_eq!(
            page.iter().map(|row| row.ts_unix).collect::<Vec<_>>(),
            vec![100, 100]
        );
        assert_eq!(total, Some(3));
        assert_eq!(marker, None);
        let (tail, total, _, marker) = store
            .list_calls_with_ingestion_watermark(UsageCallsQuery {
                limit: 1,
                cursor: Some(cursor.unwrap()),
                ..Default::default()
            })
            .await
            .unwrap();
        assert_eq!(tail[0].ts_unix, 99);
        assert_eq!(total, None);
        assert_eq!(marker, None);

        let (_, _, _, marker) = store
            .list_calls_with_ingestion_watermark(UsageCallsQuery {
                upstream: Some("github".into()),
                ..head()
            })
            .await
            .unwrap();
        assert_eq!(marker, None);
        let (_, _, _, marker) = store
            .list_calls_with_ingestion_watermark(UsageCallsQuery {
                allowed_upstreams: Some(vec!["github".into()]),
                ..head()
            })
            .await
            .unwrap();
        assert_eq!(marker, None);

        let previous_id = same_second[0].id;
        assert_eq!(store.prune_older_than(101).await.unwrap(), 3);
        let (_, _, _, marker) = store
            .list_calls_with_ingestion_watermark(head())
            .await
            .unwrap();
        assert_eq!(marker, Some(None));
        store.record_call(sample_record(101)).await.unwrap();
        let (_, _, _, marker) = store
            .list_calls_with_ingestion_watermark(head())
            .await
            .unwrap();
        assert!(marker.unwrap().unwrap() > previous_id);
    }

    #[tokio::test]
    async fn list_calls_clamps_zero_limit_to_one_row() {
        use super::super::query::UsageCallsQuery;

        let dir = tempfile::tempdir().unwrap();
        let store = UsageStore::open(dir.path().join("usage.db")).await.unwrap();
        store.record_call(sample_record(1)).await.unwrap();
        store.record_call(sample_record(2)).await.unwrap();

        let (page, total, cursor) = store
            .list_calls(UsageCallsQuery {
                since_unix: None,
                until_unix: None,
                upstream: None,
                allowed_upstreams: None,
                limit: 0,
                cursor: None,
                include_total: false,
                ..Default::default()
            })
            .await
            .unwrap();

        assert_eq!(page.len(), 1);
        assert_eq!(total, None);
        assert!(cursor.is_some());
    }

    #[tokio::test]
    async fn deep_keyset_page_stays_within_large_row_budget() {
        use super::super::query::{UsageCallsQuery, UsageCursor};

        const ROWS: i64 = 100_000;
        let dir = tempfile::tempdir().unwrap();
        let store = UsageStore::open(dir.path().join("usage.db")).await.unwrap();
        store
            .with_conn(|conn| {
                conn.execute_batch("BEGIN IMMEDIATE").map_err(super::sqlite_error)?;
                for ts in 0..ROWS {
                    conn.execute(
                        "INSERT INTO upstream_calls (ts_unix, upstream_name, tool_name, actor, outcome, elapsed_ms) VALUES (?1, 'github', 'search', 'actor', 'ok', 1)",
                        [ts],
                    )
                    .map_err(super::sqlite_error)?;
                }
                conn.execute_batch("COMMIT").map_err(super::sqlite_error)?;
                Ok(())
            })
            .await
            .unwrap();

        let page = tokio::time::timeout(
            std::time::Duration::from_secs(2),
            store.list_calls(UsageCallsQuery {
                since_unix: None,
                until_unix: None,
                upstream: None,
                allowed_upstreams: None,
                limit: 100,
                cursor: Some(UsageCursor {
                    ts_unix: 1_000,
                    id: 1_001,
                }),
                include_total: false,
                ..Default::default()
            }),
        )
        .await
        .expect("100k-row deep page exceeded the two-second regression budget")
        .unwrap();

        assert_eq!(page.0.len(), 100);
        assert_eq!(page.1, None);
        assert_eq!(page.0[0].ts_unix, 999);
    }

    /// Regression guard for the write-semaphore backpressure mechanism
    /// (`upstream/pool/usage_record.rs`): locks in the permit count and
    /// proves that once all permits are held, a further `try_acquire`
    /// fails rather than succeeding unboundedly. This is the store-level
    /// half of the backpressure proof; `call_tool` exercises the same
    /// semaphore end-to-end in `upstream/pool/tools_call.rs`.
    #[tokio::test]
    async fn write_semaphore_rejects_acquire_once_permits_are_exhausted() {
        let dir = tempfile::tempdir().unwrap();
        let store = UsageStore::open(dir.path().join("usage.db")).await.unwrap();

        let semaphore = store.write_semaphore();
        let mut held_permits = Vec::with_capacity(super::WRITE_SEMAPHORE_PERMITS);
        for _ in 0..super::WRITE_SEMAPHORE_PERMITS {
            held_permits.push(
                semaphore
                    .clone()
                    .try_acquire_owned()
                    .expect("permit available until exhausted"),
            );
        }

        assert!(
            semaphore.try_acquire().is_err(),
            "acquiring beyond WRITE_SEMAPHORE_PERMITS should fail"
        );

        // Releasing one permit frees up capacity again.
        drop(held_permits.pop());
        assert!(
            semaphore.try_acquire().is_ok(),
            "a released permit should be acquirable again"
        );
    }
    #[test]
    fn queued_sqlite_calls_do_not_occupy_blocking_workers() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .max_blocking_threads(5)
            .build()
            .unwrap();
        runtime.block_on(async {
            let directory = tempfile::tempdir().unwrap();
            let store = UsageStore::open(directory.path().join("usage.db"))
                .await
                .unwrap();
            let baseline = store.next_conn.load(std::sync::atomic::Ordering::Relaxed);
            let mut releases = Vec::new();
            let mut holders = Vec::new();
            for _ in 0..4 {
                let (release, wait) = std::sync::mpsc::channel();
                let (entered, ready) = tokio::sync::oneshot::channel();
                let copy = store.clone();
                holders.push(tokio::spawn(async move {
                    copy.with_conn(move |_| {
                        entered.send(()).unwrap();
                        wait.recv().unwrap();
                        Ok(())
                    })
                    .await
                    .unwrap();
                }));
                ready.await.unwrap();
                releases.push(release);
            }
            let copy = store.clone();
            let queued = tokio::spawn(async move { copy.with_conn(|_| Ok(())).await });
            // Observe that the queued operation selected a connection before probing
            // the blocking executor. This current-thread runtime resumes us only
            // after that task parks; all connections are held, so no DB work can run.
            while store.next_conn.load(std::sync::atomic::Ordering::Relaxed) < baseline + 5 {
                tokio::task::yield_now().await;
            }
            let probe = tokio::task::spawn_blocking(|| ());
            let result = tokio::time::timeout(std::time::Duration::from_millis(200), probe).await;
            for release in releases {
                release.send(()).unwrap();
            }
            for holder in holders {
                holder.await.unwrap();
            }
            queued.await.unwrap().unwrap();
            assert!(
                result.is_ok(),
                "queued SQLite lock must not consume the fifth blocking worker"
            );
        });
    }

    #[tokio::test]
    async fn cancelled_sqlite_caller_retains_running_connection_and_admission() {
        let directory = tempfile::tempdir().unwrap();
        let store = UsageStore::open(directory.path().join("usage.db"))
            .await
            .unwrap();
        let selected = store.next_conn.load(std::sync::atomic::Ordering::Relaxed);
        let (release, wait) = std::sync::mpsc::channel();
        let (entered, ready) = tokio::sync::oneshot::channel();
        let copy = store.clone();
        let caller = tokio::spawn(async move {
            copy.with_conn(move |_| {
                entered.send(()).unwrap();
                wait.recv().unwrap();
                Ok(())
            })
            .await
        });
        ready.await.unwrap();
        caller.abort();
        drop(caller.await);
        assert_eq!(
            store.admission.available_permits(),
            super::SQLITE_PENDING_LIMIT - 1
        );
        let connection = store.conns[selected % store.conns.len()].clone();
        assert!(connection.clone().try_lock_owned().is_err());
        release.send(()).unwrap();
        drop(connection.lock_owned().await);
        assert_eq!(
            store.admission.available_permits(),
            super::SQLITE_PENDING_LIMIT
        );
    }

    #[tokio::test]
    async fn sqlite_admission_rejects_saturation_and_recovers() {
        let directory = tempfile::tempdir().unwrap();
        let store = UsageStore::open(directory.path().join("usage.db"))
            .await
            .unwrap();
        let held = store
            .admission
            .clone()
            .acquire_many_owned(super::SQLITE_PENDING_LIMIT as u32)
            .await
            .unwrap();
        assert!(store.with_conn(|_| Ok(())).await.is_err());
        drop(held);
        store.with_conn(|_| Ok(())).await.unwrap();
    }
}

#[cfg(test)]
#[path = "rolling_prune_tests.rs"]
mod rolling_prune_tests;

#[cfg(test)]
#[path = "rolling_record_tests.rs"]
mod rolling_record_tests;

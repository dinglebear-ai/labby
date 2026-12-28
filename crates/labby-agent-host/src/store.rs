//! SQLite session index: which sessions exist, under which provider, account
//! and working directory. Implements [`crate::SessionStore`].
//!
//! Only the index is kept. Chat history stays with the agent and is read back
//! through ACP `session/load`, so there is no action log or sequence table.
//! What a client added to a session (its MCP servers and instructions) is
//! kept beside the index sealed with a [`SecretSealer`], since a server's
//! headers or environment can hold secrets; a store opened without a sealer
//! keeps none of it.
//!
//! Follows the product crate's notice store (`dispatch/codemode_notices.rs`):
//! one connection behind a mutex, each operation on a blocking worker, a
//! bounded `busy_timeout`, and a schema versioned by `user_version` and
//! `application_id` that refuses files it does not recognise. The caller
//! chooses the file and owns its private directory (the product crate's
//! `installation::secure_file::create_private_dir`), since this crate does
//! not depend on the product crate.

mod automations;
mod looks;
pub(crate) use automations::Webhook;
mod schema;

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use rusqlite::{Connection, OpenFlags, OptionalExtension, Row, params};

use crate::accounts::SecretSealer;
use crate::{
    AccountId, AgentHostError, KeptLook, OwnerId, ProviderKind, Result, SessionExtras, SessionId,
    SessionRecord, SessionStore,
};

/// Binds a sealed row to its session, so one copied onto another fails to open.
const EXTRAS_AAD: &str = "labby-agent-host/session-extras/v1:";

const COLUMNS: &str = "id, owner, provider, account, provider_session_id, \
                       working_directories, title, created_at, updated_at, read_only";

/// [`SessionStore`] over one SQLite file. Clones share the connection.
#[derive(Clone)]
pub struct SqliteSessionStore {
    db: Arc<Mutex<Connection>>,
    sealer: Option<Arc<dyn SecretSealer>>,
    /// Sessions whose extras had no key to seal them with, as the log says.
    unsealed: Arc<Mutex<HashSet<String>>>,
}

impl SqliteSessionStore {
    /// An in-memory index, for tests and stand-ins.
    pub fn memory() -> Result<Self> {
        Self::from_connection(Connection::open_in_memory()?)
    }

    /// Open or create the index at `path`. The parent directory must already
    /// exist and be private to the installation. A new file is created
    /// readable by its owner only; a symlink at `path` is refused.
    pub fn open_at(path: &Path) -> Result<Self> {
        create_private_file(path)?;
        let flags = OpenFlags::SQLITE_OPEN_READ_WRITE
            | OpenFlags::SQLITE_OPEN_NO_MUTEX
            | OpenFlags::SQLITE_OPEN_NOFOLLOW;
        Self::from_connection(Connection::open_with_flags(path, flags)?)
    }

    fn from_connection(mut connection: Connection) -> Result<Self> {
        connection.busy_timeout(Duration::from_secs(1))?;
        connection.execute_batch("PRAGMA synchronous=FULL;")?;
        schema::migrate(&mut connection)?;
        connection.busy_timeout(Duration::from_millis(250))?;
        Ok(Self {
            db: Arc::new(Mutex::new(connection)),
            sealer: None,
            unsealed: Arc::default(),
        })
    }

    /// Keep what clients add to sessions, sealed with `sealer`.
    #[must_use]
    pub fn with_sealer(mut self, sealer: Arc<dyn SecretSealer>) -> Self {
        self.sealer = Some(sealer);
        self
    }

    /// Extras as the index keeps them: `None` when there is nothing to keep, or
    /// no key to keep it with.
    fn seal_extras(&self, id: &str, extras: &SessionExtras) -> Result<Option<Vec<u8>>> {
        let unsealed = || self.unsealed.lock().unwrap_or_else(PoisonError::into_inner);
        if self.sealer.is_none() && !extras.is_empty() && unsealed().insert(id.to_owned()) {
            tracing::warn!(
                surface = "agent_host",
                session = id,
                "no key to seal with, so a restart loses this session's MCP servers, instructions, settings, offered choices, archive state, annotations and cut off replies; open the index with a sealer to keep them"
            );
        }
        let sealer = self.sealer.as_ref().filter(|_| !extras.is_empty());
        let seal = |sealer: &Arc<dyn SecretSealer>| {
            let plain = serde_json::to_vec(extras)?;
            sealer.seal(format!("{EXTRAS_AAD}{id}").as_bytes(), &plain)
        };
        sealer.map(seal).transpose()
    }

    async fn run<T: Send + 'static>(
        &self,
        work: impl FnOnce(&Connection) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        let db = Arc::clone(&self.db);
        tokio::task::spawn_blocking(move || {
            let connection = db
                .lock()
                .map_err(|_| std::io::Error::other("session store lock poisoned"))?;
            work(&connection)
        })
        .await
        .map_err(|_| std::io::Error::other("session store worker failed"))?
    }
}

impl SqliteSessionStore {
    /// Everyone's sessions, newest activity first. Only an administrator may
    /// learn of them.
    pub async fn list_everyones(&self) -> Result<Vec<SessionRecord>> {
        self.list(None).await
    }

    async fn list(&self, owner: Option<&OwnerId>) -> Result<Vec<SessionRecord>> {
        let owner = owner.map(|owner| owner.as_str().to_owned());
        let rows = self
            .run(move |db| {
                let mut query = db.prepare_cached(&format!(
                    "SELECT {COLUMNS} FROM agent_sessions {} ORDER BY updated_at DESC, id",
                    owner
                        .as_ref()
                        .map_or("WHERE ?1 IS NULL", |_| "WHERE owner = ?1")
                ))?;
                // Keep row decoding separate from stepping the query. A bad
                // column affects one session, a failed query affects the list.
                let rows = query.query_map([owner], |row| {
                    Ok((row.get::<_, String>(0).ok(), raw_row(row)))
                })?;
                Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
            })
            .await?;
        let mut records = Vec::with_capacity(rows.len());
        for (session, row) in rows {
            match row
                .map_err(AgentHostError::from)
                .and_then(RawRecord::into_record)
            {
                Ok(record) => records.push(record),
                Err(error) => tracing::warn!(
                    surface = "agent_host",
                    action = "restore",
                    session = %session.as_deref().unwrap_or("<unreadable>"),
                    kind = error.kind(),
                    %error,
                    "left out a session whose row in the index is damaged"
                ),
            }
        }
        Ok(records)
    }
}

impl SessionStore for SqliteSessionStore {
    async fn put_session(&self, record: &SessionRecord) -> Result<()> {
        self.put_sessions(std::slice::from_ref(record)).await
    }

    async fn put_sessions(&self, records: &[SessionRecord]) -> Result<()> {
        let records = records.to_vec();
        self.run(move |db| {
            let all = db.unchecked_transaction()?;
            for record in &records {
                put_row(&all, record)?;
            }
            all.commit()?;
            Ok(())
        })
        .await
    }

    async fn get_session(&self, session_id: &SessionId) -> Result<Option<SessionRecord>> {
        let id = session_id.as_str().to_owned();
        self.run(move |db| {
            db.query_row(
                &format!("SELECT {COLUMNS} FROM agent_sessions WHERE id = ?1"),
                [id],
                raw_row,
            )
            .optional()?
            .map(RawRecord::into_record)
            .transpose()
        })
        .await
    }

    /// Newest activity first (`updated_at`), ties broken by id.
    async fn list_sessions(&self, owner: &OwnerId) -> Result<Vec<SessionRecord>> {
        self.list(Some(owner)).await
    }

    async fn find_by_provider_session(
        &self,
        provider: ProviderKind,
        provider_session_id: &str,
    ) -> Result<Option<SessionRecord>> {
        let id = provider_session_id.to_owned();
        self.run(move |db| {
            db.query_row(
                &format!(
                    "SELECT {COLUMNS} FROM agent_sessions WHERE provider = ?1 AND provider_session_id = ?2 LIMIT 1"
                ),
                [provider.as_str(), id.as_str()],
                raw_row,
            )
            .optional()?
            .map(RawRecord::into_record)
            .transpose()
        })
        .await
    }

    async fn only_reads(&self, provider_session_id: &str) -> Result<bool> {
        let id = provider_session_id.to_owned();
        self.run(move |db| {
            // An agent on a disk that ignores case finds a chat by its id in
            // any case.
            Ok(db.query_row(
                "SELECT EXISTS (SELECT 1 FROM agent_read_only_sessions
                 WHERE provider_session_id = ?1 COLLATE NOCASE)",
                [id],
                |row| row.get(0),
            )?)
        })
        .await
    }

    async fn former_owner(
        &self,
        provider: ProviderKind,
        provider_session_id: &str,
    ) -> Result<Option<OwnerId>> {
        let id = provider_session_id.to_owned();
        self.run(move |db| {
            let owner: Option<String> = db
                .query_row(
                    "SELECT owner FROM agent_session_owners \
                     WHERE provider_session_id = ?1 AND provider = ?2",
                    [id.as_str(), provider.as_str()],
                    |row| row.get(0),
                )
                .optional()?;
            Ok(owner.map(OwnerId::new))
        })
        .await
    }

    /// Removing a session that is not in the index is not an error.
    async fn delete_session(&self, session_id: &SessionId) -> Result<()> {
        let id = session_id.as_str().to_owned();
        self.run(move |db| {
            let tx = db.unchecked_transaction()?;
            keep_owner(&tx, &id, None)?;
            tx.execute("DELETE FROM agent_session_extras WHERE id = ?1", [&id])?;
            tx.execute("DELETE FROM agent_sessions WHERE id = ?1", [&id])?;
            tx.commit()?;
            Ok(())
        })
        .await
    }

    async fn put_extras(&self, session_id: &SessionId, extras: &SessionExtras) -> Result<()> {
        let id = session_id.as_str().to_owned();
        let sealed = self.seal_extras(&id, extras)?;
        self.run(move |db| {
            match sealed {
                Some(sealed) => put_sealed(db, &id, &sealed)?,
                None => db.execute("DELETE FROM agent_session_extras WHERE id = ?1", [id])?,
            };
            Ok(())
        })
        .await
    }

    async fn put_look(&self, look: &KeptLook) -> Result<()> {
        self.write_look(look).await
    }

    async fn looks(&self) -> Result<Vec<KeptLook>> {
        self.read_looks().await
    }

    async fn delete_look(
        &self,
        owner: &OwnerId,
        provider: ProviderKind,
        account: &AccountId,
    ) -> Result<()> {
        let key = [owner.as_str(), provider.as_str(), account.as_str()].map(str::to_owned);
        self.run(move |db| {
            db.execute(looks::DELETE, key)?;
            Ok(())
        })
        .await
    }

    async fn get_extras(&self, session_id: &SessionId) -> Result<SessionExtras> {
        let Some(sealer) = self.sealer.clone() else {
            return Ok(SessionExtras::default());
        };
        let id = session_id.as_str().to_owned();
        self.run(move |db| read_extras(db, &*sealer, &id)).await
    }

    async fn get_all_extras(&self, session_ids: Vec<SessionId>) -> Vec<Result<SessionExtras>> {
        let count = session_ids.len();
        let Some(sealer) = self.sealer.clone() else {
            return (0..count).map(|_| Ok(SessionExtras::default())).collect();
        };
        let read = self.run(move |db| {
            let one = |id: &SessionId| read_extras(db, &*sealer, id.as_str());
            Ok(session_ids.iter().map(one).collect())
        });
        read.await.unwrap_or_else(|error| {
            let why = error.to_string();
            let failed = || AgentHostError::Io(std::io::Error::other(why.clone()));
            (0..count).map(|_| Err(failed())).collect()
        })
    }

    async fn add_sessions(
        &self,
        sessions: Vec<(SessionRecord, SessionExtras)>,
    ) -> Result<HashSet<SessionId>> {
        let mut rows = Vec::with_capacity(sessions.len());
        for (record, extras) in sessions {
            let sealed = self.seal_extras(record.id.as_str(), &extras)?;
            rows.push((record, sealed));
        }
        self.run(move |db| {
            // Rolls back when dropped. The store's lock keeps others out.
            let tx = db.unchecked_transaction()?;
            let mut added = HashSet::new();
            for (record, sealed) in rows {
                let held: bool = tx
                    .prepare_cached(
                        "SELECT EXISTS (SELECT 1 FROM agent_sessions \
                         WHERE provider_session_id = ?1 AND provider = ?2) \
                         OR EXISTS (SELECT 1 FROM agent_session_owners \
                         WHERE provider_session_id = ?1 AND provider = ?2 AND owner <> ?3)",
                    )?
                    .query_row(
                        params![
                            record.provider_session_id,
                            record.provider.as_str(),
                            record.owner.as_str()
                        ],
                        |row| row.get(0),
                    )?;
                if held {
                    continue;
                }
                put_row(&tx, &record)?;
                if let Some(sealed) = sealed {
                    put_sealed(&tx, record.id.as_str(), &sealed)?;
                }
                added.insert(record.id);
            }
            tx.commit()?;
            Ok(added)
        })
        .await
    }
}

/// Remember whose the agent session of row `id` is, before the row goes or
/// names another one, `next`.
fn keep_owner(db: &Connection, id: &str, next: Option<&SessionRecord>) -> rusqlite::Result<usize> {
    db.prepare_cached(
        "INSERT OR REPLACE INTO agent_session_owners (provider_session_id, provider, owner) \
         SELECT provider_session_id, provider, owner FROM agent_sessions \
         WHERE id = ?1 AND provider_session_id IS NOT NULL \
         AND (provider_session_id IS NOT ?2 OR provider IS NOT ?3)",
    )?
    .execute(params![
        id,
        next.and_then(|record| record.provider_session_id.as_deref()),
        next.map(|record| record.provider.as_str())
    ])
}

fn put_row(db: &Connection, record: &SessionRecord) -> Result<()> {
    keep_owner(db, record.id.as_str(), Some(record))?;
    db.prepare_cached(&format!(
        "INSERT OR REPLACE INTO agent_sessions ({COLUMNS}) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)"
    ))?
    .execute(params![
        record.id.as_str(),
        record.owner.as_str(),
        record.provider.as_str(),
        record.account.as_ref().map(AccountId::as_str),
        record.provider_session_id,
        serde_json::to_string(&record.working_directories)?,
        record.title,
        timestamp_ns(record.created_at)?,
        timestamp_ns(record.updated_at)?,
        record.read_only,
    ])?;
    if let (true, Some(id)) = (record.read_only, &record.provider_session_id) {
        db.execute(
            "INSERT OR IGNORE INTO agent_read_only_sessions VALUES (?1)",
            [id],
        )?;
    }
    Ok(())
}

fn put_sealed(db: &Connection, id: &str, sealed: &[u8]) -> rusqlite::Result<usize> {
    db.prepare_cached("INSERT OR REPLACE INTO agent_session_extras (id, sealed) VALUES (?1, ?2)")?
        .execute(params![id, sealed])
}

fn read_extras(db: &Connection, sealer: &dyn SecretSealer, id: &str) -> Result<SessionExtras> {
    let sealed: Option<Vec<u8>> = db
        .prepare_cached("SELECT sealed FROM agent_session_extras WHERE id = ?1")?
        .query_row([id], |row| row.get(0))
        .optional()?;
    let Some(sealed) = sealed else {
        return Ok(SessionExtras::default());
    };
    let plain = sealer.open(format!("{EXTRAS_AAD}{id}").as_bytes(), &sealed)?;
    serde_json::from_str(plain.expose()).map_err(|error| {
        // Its own text quotes the value, which can be a secret.
        AgentHostError::Io(std::io::Error::other(format!(
            "what Labby kept for the session cannot be read: {:?} error at column {}",
            error.classify(),
            error.column()
        )))
    })
}

/// One row as SQLite holds it, decoded outside the rusqlite callback so that
/// a bad value surfaces as the crate's own error.
struct RawRecord {
    id: String,
    owner: String,
    provider: String,
    account: Option<String>,
    provider_session_id: Option<String>,
    working_directories: String,
    title: Option<String>,
    created_at: i64,
    updated_at: i64,
    read_only: bool,
}

fn raw_row(row: &Row<'_>) -> rusqlite::Result<RawRecord> {
    Ok(RawRecord {
        id: row.get(0)?,
        owner: row.get(1)?,
        provider: row.get(2)?,
        account: row.get(3)?,
        provider_session_id: row.get(4)?,
        working_directories: row.get(5)?,
        title: row.get(6)?,
        created_at: row.get(7)?,
        updated_at: row.get(8)?,
        read_only: row.get(9)?,
    })
}

impl RawRecord {
    fn into_record(self) -> Result<SessionRecord> {
        let provider: ProviderKind =
            serde_json::from_value(serde_json::Value::String(self.provider))?;
        let working_directories: Vec<PathBuf> = serde_json::from_str(&self.working_directories)?;
        Ok(SessionRecord {
            id: SessionId::new(self.id),
            owner: OwnerId::new(self.owner),
            provider,
            account: self.account.map(AccountId::new),
            provider_session_id: self.provider_session_id,
            working_directories,
            title: self.title,
            created_at: timestamp_from_ns(self.created_at)?,
            updated_at: timestamp_from_ns(self.updated_at)?,
            read_only: self.read_only,
        })
    }
}

fn timestamp_ns(timestamp: jiff::Timestamp) -> Result<i64> {
    i64::try_from(timestamp.as_nanosecond())
        .map_err(|_| AgentHostError::InvalidRequest("session timestamp out of range".into()))
}

fn timestamp_from_ns(nanos: i64) -> Result<jiff::Timestamp> {
    jiff::Timestamp::from_nanosecond(i128::from(nanos))
        .map_err(|_| AgentHostError::InvalidRequest("stored session timestamp out of range".into()))
}

/// Create `path` owner-only if it is missing, so SQLite never creates it with
/// the process umask. An existing symlink is left for `NOFOLLOW` to refuse.
pub(crate) fn create_private_file(path: &Path) -> Result<()> {
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    match options.open(path) {
        Ok(_) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => Ok(()),
        Err(error) => Err(error.into()),
    }
}

#[cfg(test)]
mod tests;
#[cfg(test)]
pub(crate) use tests::TagSealer;

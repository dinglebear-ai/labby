//! SQLite persistence for browser identity and sanitized catalog state.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};

use base64::Engine as _;
use jiff::Timestamp;
use rusqlite::{Connection, OptionalExtension, params};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};
use uuid::Uuid;

use crate::error::{BrowserError, Result};
use crate::protocol::CatalogObservation;

mod storage;
#[cfg(test)]
mod storage_tests;
pub use storage::BrowserStorageLock;

const PAIRING_TTL_SECONDS: i64 = 300;
const MAX_PENDING_PAIRINGS: i64 = 64;
const CHALLENGE_TTL_SECONDS: i64 = 60;
const MAX_PENDING_AUTH_CHALLENGES: i64 = 64;
const MAX_CATALOG_BYTES: usize = 256 * 1024;
/// Text limits count UTF-16 units, as the extension does when it cuts page text.
const MAX_TITLE_UNITS: usize = 512;
const MAX_TOOL_NAME_UNITS: usize = 256;
const MAX_TOOL_DESCRIPTION_UNITS: usize = 8_192;
/// Room for an observation's own fields beside its tools.
const MAX_OBSERVATION_BYTES: usize = MAX_CATALOG_BYTES + 16 * 1024;
const MAX_JSON_DEPTH: usize = 32;
const MAX_SESSIONS_PER_BROWSER: i64 = 256;
const CURRENT_SCHEMA_VERSION: i64 = 4;
const DEFAULT_SESSION_PAGE_SIZE: usize = 50;
const MAX_SESSION_PAGE_SIZE: usize = 100;
// The facade owns one mutex-protected SQLite connection. Admit only one blocking
// job at a time so contention waits asynchronously instead of occupying extra
// blocking-pool threads while they wait for the same connection mutex.
const MAX_BLOCKING_STORE_JOBS: usize = 1;
pub(crate) const MAX_CANCELLATION_AUDIT_CLEANUPS: usize = 16;

/// Durable paired browser.
#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema, PartialEq, Eq)]
pub struct BrowserRecord {
    pub id: String,
    pub display_name: String,
    pub extension_id: String,
    #[serde(skip_serializing)]
    pub public_key: Vec<u8>,
    pub paired_at: i64,
    pub last_seen_at: Option<i64>,
    pub revoked_at: Option<i64>,
}

/// Sanitized browser document and its observed WebMCP catalog.
#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema, PartialEq)]
pub struct DocumentSession {
    pub id: String,
    pub browser_id: String,
    pub tab_id: i64,
    pub document_id: String,
    pub origin: String,
    pub sanitized_path: String,
    pub page_title: String,
    pub catalog_revision: i64,
    pub catalog_fingerprint: String,
    /// Server-computed binding to the reviewed catalog contents.
    pub catalog_digest: String,
    pub tools: Vec<crate::protocol::ToolDescriptor>,
    pub enabled: bool,
    pub status: String,
    pub last_seen_at: i64,
}

/// Metadata-only session projection used by bounded administrative listings.
#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema, PartialEq, Eq)]
pub struct DocumentSessionSummary {
    pub id: String,
    pub browser_id: String,
    pub tab_id: i64,
    pub document_id: String,
    pub origin: String,
    pub sanitized_path: String,
    pub page_title: String,
    pub catalog_revision: i64,
    /// Fixed-size digest of the fingerprint the browser reported, which may be
    /// the page's whole catalog. `session` returns the reported value.
    pub catalog_fingerprint: String,
    pub tool_count: usize,
    pub enabled: bool,
    pub status: String,
    pub last_seen_at: i64,
}

/// One stable page of session summaries.
#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema, PartialEq, Eq)]
pub struct SessionPage {
    pub sessions: Vec<DocumentSessionSummary>,
    pub next_cursor: Option<String>,
}

/// Pairing state.
#[derive(Clone, Copy, Debug, Deserialize, Serialize, JsonSchema, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum PairingStatus {
    Pending,
    Approved,
    Rejected,
    Expired,
}

impl PairingStatus {
    fn parse(value: &str) -> Result<Self> {
        match value {
            "pending" => Ok(Self::Pending),
            "approved" => Ok(Self::Approved),
            "rejected" => Ok(Self::Rejected),
            "expired" => Ok(Self::Expired),
            other => Err(BrowserError::InvalidRequest(format!(
                "unknown pairing status `{other}`"
            ))),
        }
    }
}

/// Durable pairing request, never containing private key material.
#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema, PartialEq, Eq)]
pub struct PairingRequest {
    pub id: String,
    pub display_name: String,
    pub extension_id: String,
    #[serde(skip_serializing)]
    pub public_key: Vec<u8>,
    pub status: PairingStatus,
    pub expires_at: i64,
    pub browser_id: Option<String>,
}

impl PairingRequest {
    /// Short out-of-band fingerprint that binds operator approval to this exact key.
    #[must_use]
    pub fn pairing_fingerprint(&self) -> String {
        derive_pairing_fingerprint(&self.id, &self.extension_id, &self.public_key)
    }
}

/// One-time authentication challenge.
#[derive(Clone, Debug)]
pub(crate) struct AuthChallenge {
    pub id: String,
    pub browser_id: String,
    pub nonce: Vec<u8>,
    pub expires_at: i64,
}

/// Cloneable async SQLite facade. Blocking work always runs on Tokio's blocking pool.
#[derive(Clone)]
pub struct Store {
    inner: Arc<BlockingStore>,
    permits: Arc<tokio::sync::Semaphore>,
    cancellation_cleanup_permits: Arc<tokio::sync::Semaphore>,
}

struct BlockingStore {
    path: PathBuf,
    connection: Mutex<Connection>,
    // Declared after SQLite so the connection closes before ownership releases.
    _ownership: Option<storage::Ownership>,
}

impl Store {
    #[cfg(test)]
    pub(crate) async fn hold_executor_for_test(&self) -> tokio::sync::OwnedSemaphorePermit {
        Arc::clone(&self.permits)
            .acquire_owned()
            .await
            .expect("browser store test executor remains open")
    }

    /// Open a database and apply the transactional browser schema.
    pub async fn open(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref().to_path_buf();
        Self::run_blocking(move || BlockingStore::open(path))
            .await
            .map(Self::from_blocking)
    }

    /// Open an in-memory store for tests.
    pub async fn memory() -> Result<Self> {
        Self::run_blocking(BlockingStore::memory)
            .await
            .map(Self::from_blocking)
    }

    /// Database path for diagnostics.
    #[must_use]
    pub fn path(&self) -> &Path {
        self.inner.path.as_path()
    }

    fn from_blocking(inner: BlockingStore) -> Self {
        Self {
            inner: Arc::new(inner),
            permits: Arc::new(tokio::sync::Semaphore::new(MAX_BLOCKING_STORE_JOBS)),
            cancellation_cleanup_permits: Arc::new(tokio::sync::Semaphore::new(
                MAX_CANCELLATION_AUDIT_CLEANUPS,
            )),
        }
    }

    pub(crate) fn try_acquire_cancellation_cleanup(
        &self,
    ) -> Option<tokio::sync::OwnedSemaphorePermit> {
        Arc::clone(&self.cancellation_cleanup_permits)
            .try_acquire_owned()
            .ok()
    }

    #[cfg(test)]
    pub(crate) fn available_cancellation_cleanups(&self) -> usize {
        self.cancellation_cleanup_permits.available_permits()
    }

    #[cfg(test)]
    pub(crate) async fn wait_for_cancellation_cleanups_for_test(&self) {
        let permits = Arc::clone(&self.cancellation_cleanup_permits)
            .acquire_many_owned(MAX_CANCELLATION_AUDIT_CLEANUPS as u32)
            .await
            .expect("browser cancellation cleanup semaphore remains open");
        drop(permits);
    }

    #[cfg(test)]
    pub(crate) async fn audit_outcome_for_test(
        &self,
        id: &str,
    ) -> Result<(String, Option<String>)> {
        let id = id.to_owned();
        self.call(move |store| {
            store
                .lock()?
                .query_row(
                    "SELECT outcome,error_kind FROM invocation_audits WHERE id=?1",
                    [id],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .map_err(Into::into)
        })
        .await
    }

    #[cfg(test)]
    pub(crate) async fn audit_outcomes_for_tool_for_test(
        &self,
        tool_name: &str,
    ) -> Result<Vec<(String, Option<String>)>> {
        let tool_name = tool_name.to_owned();
        self.call(move |store| {
            let connection = store.lock()?;
            let mut statement = connection.prepare(
                "SELECT outcome,error_kind FROM invocation_audits WHERE tool_name=?1 ORDER BY created_at,id",
            )?;
            let rows = statement.query_map([tool_name], |row| Ok((row.get(0)?, row.get(1)?)))?;
            rows.collect::<rusqlite::Result<Vec<_>>>().map_err(Into::into)
        })
        .await
    }

    async fn call<T>(
        &self,
        operation: impl FnOnce(&BlockingStore) -> Result<T> + Send + 'static,
    ) -> Result<T>
    where
        T: Send + 'static,
    {
        let inner = Arc::clone(&self.inner);
        let permit = Arc::clone(&self.permits)
            .acquire_owned()
            .await
            .map_err(|_| {
                BrowserError::InvalidRequest("browser store executor closed".to_string())
            })?;
        Self::run_blocking(move || {
            let _permit = permit;
            operation(&inner)
        })
        .await
    }

    async fn run_blocking<T>(operation: impl FnOnce() -> Result<T> + Send + 'static) -> Result<T>
    where
        T: Send + 'static,
    {
        tokio::task::spawn_blocking(operation)
            .await
            .map_err(|error| {
                BrowserError::InvalidRequest(format!("browser store worker failed: {error}"))
            })?
    }

    pub async fn request_pairing(
        &self,
        display_name: &str,
        extension_id: &str,
        public_key: Vec<u8>,
    ) -> Result<PairingRequest> {
        let display_name = display_name.to_owned();
        let extension_id = extension_id.to_owned();
        self.call(move |store| store.request_pairing(&display_name, &extension_id, public_key))
            .await
    }
    pub async fn pairing(&self, id: &str) -> Result<Option<PairingRequest>> {
        let id = id.to_owned();
        self.call(move |s| s.pairing(&id)).await
    }
    pub async fn pending_pairings(&self) -> Result<Vec<PairingRequest>> {
        self.call(BlockingStore::pending_pairings).await
    }
    pub async fn approve_pairing(
        &self,
        id: &str,
        pairing_fingerprint: &str,
    ) -> Result<BrowserRecord> {
        let id = id.to_owned();
        let pairing_fingerprint = pairing_fingerprint.to_owned();
        self.call(move |s| s.approve_pairing(&id, &pairing_fingerprint))
            .await
    }
    pub async fn browser(&self, id: &str) -> Result<Option<BrowserRecord>> {
        let id = id.to_owned();
        self.call(move |s| s.browser(&id)).await
    }
    pub async fn browsers(&self) -> Result<Vec<BrowserRecord>> {
        self.call(BlockingStore::browsers).await
    }
    pub async fn revoke_browser(&self, id: &str) -> Result<BrowserRecord> {
        let id = id.to_owned();
        self.call(move |s| s.revoke_browser(&id)).await
    }
    pub(crate) async fn create_challenge(&self, id: &str) -> Result<AuthChallenge> {
        let id = id.to_owned();
        self.call(move |s| s.create_challenge(&id)).await
    }
    pub(crate) async fn challenge(&self, id: &str) -> Result<AuthChallenge> {
        let id = id.to_owned();
        self.call(move |s| s.challenge(&id)).await
    }
    pub(crate) async fn take_challenge(&self, id: &str) -> Result<AuthChallenge> {
        let id = id.to_owned();
        self.call(move |s| s.take_challenge(&id)).await
    }
    pub(crate) async fn touch_browser(&self, id: &str) -> Result<()> {
        let id = id.to_owned();
        self.call(move |s| s.touch_browser(&id)).await
    }
    pub async fn observe(&self, id: &str, observation: &CatalogObservation) -> Result<()> {
        let id = id.to_owned();
        let observation = observation.clone();
        self.call(move |s| s.observe(&id, &observation)).await
    }
    pub async fn sessions(
        &self,
        cursor: Option<&str>,
        limit: Option<usize>,
    ) -> Result<SessionPage> {
        let cursor = cursor.map(str::to_owned);
        self.call(move |s| s.sessions(cursor.as_deref(), limit))
            .await
    }
    pub async fn session(&self, id: &str) -> Result<DocumentSession> {
        let id = id.to_owned();
        self.call(move |s| s.session(&id)).await
    }
    pub async fn set_session_enabled(
        &self,
        id: &str,
        enabled: bool,
        catalog_digest: &str,
    ) -> Result<DocumentSession> {
        let id = id.to_owned();
        let catalog_digest = catalog_digest.to_owned();
        self.call(move |s| s.set_session_enabled(&id, enabled, &catalog_digest))
            .await
    }
    pub async fn close_document(
        &self,
        browser_id: &str,
        tab_id: i64,
        document_id: &str,
    ) -> Result<()> {
        let browser_id = browser_id.to_owned();
        let document_id = document_id.to_owned();
        self.call(move |s| s.close_document(&browser_id, tab_id, &document_id))
            .await
    }
    pub async fn validate_call(
        &self,
        browser_id: &str,
        tab_id: i64,
        document_id: &str,
        revision: i64,
        catalog_digest: &str,
        tool_name: &str,
    ) -> Result<String> {
        let browser_id = browser_id.to_owned();
        let document_id = document_id.to_owned();
        let catalog_digest = catalog_digest.to_owned();
        let tool_name = tool_name.to_owned();
        self.call(move |s| {
            s.validate_call(
                &browser_id,
                tab_id,
                &document_id,
                revision,
                &catalog_digest,
                &tool_name,
            )
        })
        .await
    }
    pub(crate) async fn begin_invocation(
        &self,
        id: &str,
        browser_id: &str,
        tab_id: i64,
        document_id: &str,
        tool_name: &str,
        revision: i64,
    ) -> Result<()> {
        let id = id.to_owned();
        let browser_id = browser_id.to_owned();
        let document_id = document_id.to_owned();
        let tool_name = tool_name.to_owned();
        self.call(move |s| {
            s.begin_invocation(&id, &browser_id, tab_id, &document_id, &tool_name, revision)
        })
        .await
    }
    pub(crate) async fn finish_invocation(
        &self,
        id: &str,
        result: &Result<serde_json::Value>,
        duration_ms: i64,
    ) -> Result<()> {
        let id = id.to_owned();
        let (outcome, error_kind) = match result {
            Ok(_) => ("succeeded", None),
            Err(error) => ("failed", Some(error.kind().to_string())),
        };
        self.call(move |s| {
            s.finish_invocation_parts(&id, outcome, error_kind.as_deref(), duration_ms)
        })
        .await
    }

    pub(crate) async fn finish_invocation_outcome(
        &self,
        id: &str,
        outcome: &'static str,
        error_kind: Option<String>,
        duration_ms: i64,
    ) -> Result<()> {
        let id = id.to_owned();
        self.call(move |s| {
            s.finish_invocation_parts(&id, outcome, error_kind.as_deref(), duration_ms)
        })
        .await
    }
    pub(crate) async fn abandon_invocation(
        &self,
        id: &str,
        browser_id: &str,
        tab_id: i64,
        document_id: &str,
        tool_name: &str,
        catalog_revision: i64,
        duration_ms: i64,
    ) -> Result<()> {
        let id = id.to_owned();
        let browser_id = browser_id.to_owned();
        let document_id = document_id.to_owned();
        let tool_name = tool_name.to_owned();
        self.call(move |s| {
            s.abandon_invocation(
                &id,
                &browser_id,
                tab_id,
                &document_id,
                &tool_name,
                catalog_revision,
                duration_ms,
            )
        })
        .await
    }
}

impl BlockingStore {
    fn open(path: PathBuf) -> Result<Self> {
        let (path, ownership) = storage::prepare(&path)?;
        let connection = Connection::open(&path)?;
        connection.pragma_update(None, "journal_mode", "WAL")?;
        connection.pragma_update(None, "foreign_keys", "ON")?;
        connection.busy_timeout(std::time::Duration::from_secs(5))?;
        migrate(&connection)?;
        Ok(Self {
            path,
            connection: Mutex::new(connection),
            _ownership: Some(ownership),
        })
    }

    /// Open an in-memory store for tests.
    fn memory() -> Result<Self> {
        let connection = Connection::open_in_memory()?;
        connection.pragma_update(None, "foreign_keys", "ON")?;
        migrate(&connection)?;
        Ok(Self {
            path: PathBuf::from(":memory:"),
            connection: Mutex::new(connection),
            _ownership: None,
        })
    }

    /// Create or reuse one pending pairing request. A retry may reuse only the
    /// exact identity that created the pending request; its expiry,
    /// operator-visible metadata, and credential are immutable until it resolves.
    fn request_pairing(
        &self,
        display_name: &str,
        extension_id: &str,
        public_key: Vec<u8>,
    ) -> Result<PairingRequest> {
        validate_pairing_input(display_name, extension_id, &public_key)?;
        let now = now_seconds()?;
        let expires_at = now + PAIRING_TTL_SECONDS;
        let mut connection = self.lock()?;
        let transaction = connection.transaction()?;
        transaction.execute(
            "DELETE FROM browser_pairing_requests WHERE status='expired' AND resolved_at IS NOT NULL AND resolved_at<=?1",
            params![now - PAIRING_TTL_SECONDS],
        )?;
        transaction.execute(
            "UPDATE browser_pairing_requests SET status='expired', resolved_at=?1 WHERE status='pending' AND expires_at<=?1",
            params![now],
        )?;
        let existing = transaction
            .query_row(
                "SELECT id,extension_id FROM browser_pairing_requests WHERE public_key=?1 AND status='pending' LIMIT 1",
                params![&public_key],
                |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
            )
            .optional()?;
        let id = if let Some((id, existing_extension_id)) = existing {
            if existing_extension_id != extension_id {
                return Err(BrowserError::InvalidRequest(
                    "a pairing request is already pending for this browser identity".to_string(),
                ));
            }
            id
        } else {
            let pending: i64 = transaction.query_row(
                "SELECT COUNT(*) FROM browser_pairing_requests WHERE status='pending'",
                [],
                |row| row.get(0),
            )?;
            if pending >= MAX_PENDING_PAIRINGS {
                return Err(BrowserError::ServerBusy);
            }
            let id = Uuid::new_v4().to_string();
            transaction.execute(
                "INSERT INTO browser_pairing_requests(id,display_name,extension_id,public_key,status,expires_at,created_at) VALUES(?1,?2,?3,?4,'pending',?5,?6)",
                params![id, display_name, extension_id, public_key, expires_at, now],
            )?;
            id
        };
        transaction.commit()?;
        drop(connection);
        self.pairing(&id)?.ok_or(BrowserError::NotFound)
    }

    /// Read current pairing state, expiring stale requests atomically.
    fn pairing(&self, id: &str) -> Result<Option<PairingRequest>> {
        let now = now_seconds()?;
        let connection = self.lock()?;
        connection.execute(
            "UPDATE browser_pairing_requests SET status='expired', resolved_at=?1 WHERE id=?2 AND status='pending' AND expires_at<=?1",
            params![now, id],
        )?;
        pairing_row(&connection, id)
    }

    /// List pending pairing requests for operator approval.
    fn pending_pairings(&self) -> Result<Vec<PairingRequest>> {
        let now = now_seconds()?;
        let connection = self.lock()?;
        connection.execute(
            "UPDATE browser_pairing_requests SET status='expired', resolved_at=?1 WHERE status='pending' AND expires_at<=?1",
            params![now],
        )?;
        let mut statement = connection.prepare(
            "SELECT id,display_name,extension_id,public_key,status,expires_at,browser_id FROM browser_pairing_requests WHERE status='pending' ORDER BY created_at",
        )?;
        statement
            .query_map([], map_pairing)?
            .collect::<rusqlite::Result<Vec<_>>>()
            .map_err(Into::into)
    }

    /// Approve a pairing and create the durable browser identity.
    fn approve_pairing(&self, id: &str, pairing_fingerprint: &str) -> Result<BrowserRecord> {
        let now = now_seconds()?;
        let mut connection = self.lock()?;
        let transaction = connection.transaction()?;
        let pairing = pairing_row(&transaction, id)?.ok_or(BrowserError::NotFound)?;
        if pairing.status != PairingStatus::Pending || pairing.expires_at <= now {
            return Err(BrowserError::InvalidRequest(
                "pairing request is not pending".to_string(),
            ));
        }
        if !pairing
            .pairing_fingerprint()
            .eq_ignore_ascii_case(pairing_fingerprint)
        {
            return Err(BrowserError::InvalidRequest(
                "pairing fingerprint does not match".to_string(),
            ));
        }
        transaction.execute(
            "UPDATE document_sessions SET enabled=0,status='closed',last_seen_at=?1 WHERE browser_id IN (SELECT id FROM browsers WHERE public_key=?2 AND revoked_at IS NULL) AND status='active'",
            params![now, &pairing.public_key],
        )?;
        transaction.execute(
            "UPDATE browser_auth_challenges SET used_at=?1 WHERE browser_id IN (SELECT id FROM browsers WHERE public_key=?2 AND revoked_at IS NULL) AND used_at IS NULL",
            params![now, &pairing.public_key],
        )?;
        transaction.execute(
            "UPDATE browsers SET revoked_at=?1 WHERE public_key=?2 AND revoked_at IS NULL",
            params![now, &pairing.public_key],
        )?;
        let browser_id = Uuid::new_v4().to_string();
        transaction.execute(
            "INSERT INTO browsers(id,display_name,extension_id,public_key,paired_at) VALUES(?1,?2,?3,?4,?5)",
            params![browser_id, pairing.display_name, pairing.extension_id, pairing.public_key, now],
        )?;
        transaction.execute(
            "UPDATE browser_pairing_requests SET status='approved',browser_id=?1,resolved_at=?2 WHERE id=?3",
            params![browser_id, now, id],
        )?;
        transaction.commit()?;
        drop(connection);
        self.browser(&browser_id)?.ok_or(BrowserError::NotFound)
    }

    /// Fetch an active or revoked browser by id.
    fn browser(&self, id: &str) -> Result<Option<BrowserRecord>> {
        self.lock()?
            .query_row(
                "SELECT id,display_name,extension_id,public_key,paired_at,last_seen_at,revoked_at FROM browsers WHERE id=?1",
                [id],
                map_browser,
            )
            .optional()
            .map_err(Into::into)
    }

    /// List durable browsers without exposing public-key bytes.
    fn browsers(&self) -> Result<Vec<BrowserRecord>> {
        let connection = self.lock()?;
        let mut statement = connection.prepare(
            "SELECT id,display_name,extension_id,public_key,paired_at,last_seen_at,revoked_at FROM browsers ORDER BY paired_at DESC",
        )?;
        statement
            .query_map([], map_browser)?
            .collect::<rusqlite::Result<Vec<_>>>()
            .map_err(Into::into)
    }

    /// Revoke one active browser identity and disable all of its sessions.
    fn revoke_browser(&self, id: &str) -> Result<BrowserRecord> {
        let now = now_seconds()?;
        let mut connection = self.lock()?;
        let transaction = connection.transaction()?;
        let changed = transaction.execute(
            "UPDATE browsers SET revoked_at=?1 WHERE id=?2 AND revoked_at IS NULL",
            params![now, id],
        )?;
        if changed != 1 {
            return Err(BrowserError::NotFound);
        }
        transaction.execute(
            "UPDATE document_sessions SET enabled=0,status='closed',last_seen_at=?1 WHERE browser_id=?2 AND status='active'",
            params![now, id],
        )?;
        transaction.execute(
            "UPDATE browser_auth_challenges SET used_at=?1 WHERE browser_id=?2 AND used_at IS NULL",
            params![now, id],
        )?;
        transaction.commit()?;
        drop(connection);
        self.browser(id)?.ok_or(BrowserError::NotFound)
    }

    /// Create or reuse one live challenge for an active browser.
    pub(crate) fn create_challenge(&self, browser_id: &str) -> Result<AuthChallenge> {
        let now = now_seconds()?;
        let mut connection = self.lock()?;
        let transaction = connection.transaction()?;
        let active = transaction
            .query_row(
                "SELECT 1 FROM browsers WHERE id=?1 AND revoked_at IS NULL",
                [browser_id],
                |_| Ok(()),
            )
            .optional()?
            .is_some();
        if !active {
            return Err(BrowserError::AuthenticationFailed);
        }
        transaction.execute(
            "DELETE FROM browser_auth_challenges WHERE used_at IS NOT NULL OR expires_at<=?1",
            params![now],
        )?;
        if let Some(challenge) = transaction
            .query_row(
                "SELECT id,browser_id,nonce,expires_at FROM browser_auth_challenges WHERE browser_id=?1 AND used_at IS NULL AND expires_at>?2 ORDER BY created_at DESC LIMIT 1",
                params![browser_id, now],
                map_challenge,
            )
            .optional()?
        {
            transaction.commit()?;
            return Ok(challenge);
        }
        let pending: i64 = transaction.query_row(
            "SELECT COUNT(*) FROM browser_auth_challenges WHERE used_at IS NULL AND expires_at>?1",
            params![now],
            |row| row.get(0),
        )?;
        if pending >= MAX_PENDING_AUTH_CHALLENGES {
            return Err(BrowserError::ServerBusy);
        }
        let challenge = AuthChallenge {
            id: Uuid::new_v4().to_string(),
            browser_id: browser_id.to_string(),
            nonce: Uuid::new_v4().as_bytes().to_vec(),
            expires_at: now + CHALLENGE_TTL_SECONDS,
        };
        transaction.execute(
            "INSERT INTO browser_auth_challenges(id,browser_id,nonce,expires_at,created_at) VALUES(?1,?2,?3,?4,?5)",
            params![challenge.id, challenge.browser_id, challenge.nonce, challenge.expires_at, now],
        )?;
        transaction.commit()?;
        Ok(challenge)
    }

    /// Read one live challenge without consuming it.
    pub(crate) fn challenge(&self, id: &str) -> Result<AuthChallenge> {
        let now = now_seconds()?;
        let connection = self.lock()?;
        let challenge = connection
            .query_row(
                "SELECT id,browser_id,nonce,expires_at FROM browser_auth_challenges WHERE id=?1 AND used_at IS NULL",
                [id],
                map_challenge,
            )
            .optional()?
            .ok_or(BrowserError::AuthenticationFailed)?;
        if challenge.expires_at <= now {
            return Err(BrowserError::AuthenticationFailed);
        }
        Ok(challenge)
    }

    /// Atomically consume a challenge.
    pub(crate) fn take_challenge(&self, id: &str) -> Result<AuthChallenge> {
        let now = now_seconds()?;
        let connection = self.lock()?;
        let challenge = connection
            .query_row(
                "SELECT id,browser_id,nonce,expires_at FROM browser_auth_challenges WHERE id=?1 AND used_at IS NULL",
                [id],
                map_challenge,
            )
            .optional()?
            .ok_or(BrowserError::AuthenticationFailed)?;
        if challenge.expires_at <= now {
            return Err(BrowserError::AuthenticationFailed);
        }
        let updated = connection.execute(
            "UPDATE browser_auth_challenges SET used_at=?1 WHERE id=?2 AND used_at IS NULL",
            params![now, id],
        )?;
        if updated != 1 {
            return Err(BrowserError::AuthenticationFailed);
        }
        Ok(challenge)
    }

    /// Mark one browser as recently authenticated.
    pub(crate) fn touch_browser(&self, id: &str) -> Result<()> {
        let updated = self.lock()?.execute(
            "UPDATE browsers SET last_seen_at=?1 WHERE id=?2 AND revoked_at IS NULL",
            params![now_seconds()?, id],
        )?;
        if updated == 1 {
            Ok(())
        } else {
            Err(BrowserError::AuthenticationFailed)
        }
    }

    /// Persist a sanitized document/catalog observation.
    fn observe(&self, browser_id: &str, observation: &CatalogObservation) -> Result<()> {
        validate_observation(observation)?;
        let now = now_seconds()?;
        let catalog = serde_json::to_string(&observation.tools)?;
        self.lock()?.execute(
            "INSERT INTO document_sessions(id,browser_id,tab_id,document_id,origin,sanitized_path,page_title,catalog_revision,catalog_fingerprint,catalog_json,status,connected_at,last_seen_at) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,'active',?11,?11) ON CONFLICT(browser_id,tab_id,document_id) DO UPDATE SET origin=excluded.origin,sanitized_path=excluded.sanitized_path,page_title=excluded.page_title,enabled=CASE WHEN document_sessions.catalog_revision=excluded.catalog_revision AND document_sessions.catalog_fingerprint=excluded.catalog_fingerprint AND document_sessions.catalog_json=excluded.catalog_json AND document_sessions.origin=excluded.origin THEN document_sessions.enabled ELSE 0 END,catalog_revision=excluded.catalog_revision,catalog_fingerprint=excluded.catalog_fingerprint,catalog_json=excluded.catalog_json,status='active',last_seen_at=excluded.last_seen_at",
            params![Uuid::new_v4().to_string(), browser_id, observation.tab_id, observation.document_id, observation.origin, observation.sanitized_path, observation.page_title, observation.catalog_revision, observation.catalog_fingerprint, catalog, now],
        )?;
        self.lock()?.execute(
            "DELETE FROM document_sessions WHERE browser_id=?1 AND id IN (SELECT id FROM document_sessions WHERE browser_id=?1 ORDER BY last_seen_at DESC, id DESC LIMIT -1 OFFSET ?2)",
            params![browser_id, MAX_SESSIONS_PER_BROWSER],
        )?;
        Ok(())
    }

    /// List a bounded, metadata-only page in stable `(connected_at,id)` order.
    fn sessions(&self, cursor: Option<&str>, limit: Option<usize>) -> Result<SessionPage> {
        let limit = limit.unwrap_or(DEFAULT_SESSION_PAGE_SIZE);
        if limit == 0 || limit > MAX_SESSION_PAGE_SIZE {
            return Err(BrowserError::InvalidRequest(format!(
                "session page limit must be between 1 and {MAX_SESSION_PAGE_SIZE}"
            )));
        }
        let (cursor_connected, cursor_id) = cursor
            .map(decode_session_cursor)
            .transpose()?
            .unwrap_or((i64::MAX, String::from("\u{10ffff}")));
        let connection = self.lock()?;
        let mut statement = connection.prepare(
            "SELECT id,browser_id,tab_id,document_id,origin,sanitized_path,page_title,catalog_revision,catalog_fingerprint,json_array_length(catalog_json),enabled,status,last_seen_at,connected_at FROM document_sessions WHERE (connected_at < ?1 OR (connected_at = ?1 AND id < ?2)) ORDER BY connected_at DESC,id DESC LIMIT ?3",
        )?;
        let mut sessions = statement
            .query_map(
                params![
                    cursor_connected,
                    cursor_id,
                    i64::try_from(limit + 1).unwrap_or(i64::MAX)
                ],
                |row| Ok((map_session_summary(row)?, row.get::<_, i64>(13)?)),
            )?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let next_cursor = if sessions.len() > limit {
            sessions.truncate(limit);
            sessions
                .last()
                .map(|(session, connected_at)| encode_session_cursor(*connected_at, &session.id))
        } else {
            None
        };
        Ok(SessionPage {
            sessions: sessions.into_iter().map(|(session, _)| session).collect(),
            next_cursor,
        })
    }

    /// Fetch one exact session including its bounded catalog.
    fn session(&self, id: &str) -> Result<DocumentSession> {
        self.lock()?.query_row(
            "SELECT id,browser_id,tab_id,document_id,origin,sanitized_path,page_title,catalog_revision,catalog_fingerprint,catalog_json,enabled,status,last_seen_at FROM document_sessions WHERE id=?1",
            [id], map_session,
        ).optional()?.ok_or(BrowserError::NotFound)
    }

    /// Explicitly enable or disable calls for one immutable document session.
    fn set_session_enabled(
        &self,
        session_id: &str,
        enabled: bool,
        catalog_digest: &str,
    ) -> Result<DocumentSession> {
        let connection = self.lock()?;
        let session = connection.query_row(
            "SELECT id,browser_id,tab_id,document_id,origin,sanitized_path,page_title,catalog_revision,catalog_fingerprint,catalog_json,enabled,status,last_seen_at FROM document_sessions WHERE id=?1",
            [session_id], map_session,
        ).optional()?.ok_or(BrowserError::NotFound)?;
        if enabled && session.catalog_digest != catalog_digest {
            return Err(BrowserError::StaleDocument);
        }
        let changed = connection.execute(
            "UPDATE document_sessions SET enabled=?1 WHERE id=?2 AND status='active'",
            params![enabled, session_id],
        )?;
        if changed != 1 {
            return Err(BrowserError::NotFound);
        }
        connection
            .query_row(
                "SELECT id,browser_id,tab_id,document_id,origin,sanitized_path,page_title,catalog_revision,catalog_fingerprint,catalog_json,enabled,status,last_seen_at FROM document_sessions WHERE id=?1",
                [session_id],
                map_session,
            )
            .map_err(Into::into)
    }

    /// Close an exact document without affecting another navigation in the same tab.
    fn close_document(&self, browser_id: &str, tab_id: i64, document_id: &str) -> Result<()> {
        self.lock()?.execute(
            "UPDATE document_sessions SET status='closed',enabled=0,last_seen_at=?1 WHERE browser_id=?2 AND tab_id=?3 AND document_id=?4",
            params![now_seconds()?, browser_id, tab_id, document_id],
        )?;
        Ok(())
    }

    /// Fail closed unless a call targets an enabled active session and an observed tool.
    fn validate_call(
        &self,
        browser_id: &str,
        tab_id: i64,
        document_id: &str,
        catalog_revision: i64,
        catalog_digest: &str,
        tool_name: &str,
    ) -> Result<String> {
        let session = self.lock()?.query_row(
            "SELECT ds.id,ds.browser_id,ds.tab_id,ds.document_id,ds.origin,ds.sanitized_path,ds.page_title,ds.catalog_revision,ds.catalog_fingerprint,ds.catalog_json,ds.enabled,ds.status,ds.last_seen_at FROM document_sessions ds JOIN browsers b ON b.id=ds.browser_id WHERE ds.browser_id=?1 AND ds.tab_id=?2 AND ds.document_id=?3 AND b.revoked_at IS NULL",
            params![browser_id, tab_id, document_id],
            map_session,
        ).optional()?.ok_or(BrowserError::StaleDocument)?;
        if !session.enabled
            || session.status != "active"
            || session.catalog_revision != catalog_revision
            || session.catalog_digest != catalog_digest
        {
            return Err(BrowserError::StaleDocument);
        }
        if !session.tools.iter().any(|tool| tool.name == tool_name) {
            return Err(BrowserError::InvalidRequest(
                "tool is not present in the enabled observed catalog".to_string(),
            ));
        }
        Ok(session.catalog_fingerprint)
    }

    /// Persist the redacted start of an accepted invocation.
    pub(crate) fn begin_invocation(
        &self,
        id: &str,
        browser_id: &str,
        tab_id: i64,
        document_id: &str,
        tool_name: &str,
        catalog_revision: i64,
    ) -> Result<()> {
        let connection = self.lock()?;
        let session_id: Option<String> = connection
            .query_row(
                "SELECT id FROM document_sessions WHERE browser_id=?1 AND tab_id=?2 AND document_id=?3",
                params![browser_id, tab_id, document_id],
                |row| row.get(0),
            )
            .optional()?;
        connection.execute(
            "INSERT INTO invocation_audits(id,browser_id,session_id,tool_name,catalog_revision,outcome,error_kind,duration_ms,created_at) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9) ON CONFLICT(id) DO NOTHING",
            params![id, browser_id, session_id, tool_name, catalog_revision, "started", Option::<String>::None, 0, now_seconds()?],
        )?;
        Ok(())
    }

    /// Finish a previously accepted invocation without persisting arguments or results.
    fn finish_invocation_parts(
        &self,
        id: &str,
        outcome: &str,
        error_kind: Option<&str>,
        duration_ms: i64,
    ) -> Result<()> {
        self.lock()?.execute(
            "UPDATE invocation_audits SET outcome=?1,error_kind=?2,duration_ms=?3 WHERE id=?4 AND outcome='started'",
            params![outcome, error_kind, duration_ms, id],
        )?;
        Ok(())
    }

    /// Mark a runtime-dropped invocation abandoned.
    pub(crate) fn abandon_invocation(
        &self,
        id: &str,
        browser_id: &str,
        tab_id: i64,
        document_id: &str,
        tool_name: &str,
        catalog_revision: i64,
        duration_ms: i64,
    ) -> Result<()> {
        let connection = self.lock()?;
        let session_id: Option<String> = connection
            .query_row(
                "SELECT id FROM document_sessions WHERE browser_id=?1 AND tab_id=?2 AND document_id=?3",
                params![browser_id, tab_id, document_id],
                |row| row.get(0),
            )
            .optional()?;
        connection.execute(
            "INSERT INTO invocation_audits(id,browser_id,session_id,tool_name,catalog_revision,outcome,error_kind,duration_ms,created_at) VALUES(?1,?2,?3,?4,?5,'abandoned','caller_cancelled',?6,?7) ON CONFLICT(id) DO UPDATE SET outcome='abandoned',error_kind='caller_cancelled',duration_ms=excluded.duration_ms WHERE invocation_audits.outcome='started'",
            params![id, browser_id, session_id, tool_name, catalog_revision, duration_ms, now_seconds()?],
        )?;
        Ok(())
    }

    fn lock(&self) -> Result<MutexGuard<'_, Connection>> {
        self.connection
            .lock()
            .map_err(|_| BrowserError::InvalidRequest("browser store lock poisoned".to_string()))
    }
}

fn now_seconds() -> Result<i64> {
    Ok(Timestamp::now().as_second())
}

fn validate_pairing_input(display_name: &str, extension_id: &str, public_key: &[u8]) -> Result<()> {
    if display_name.trim().is_empty() || display_name.chars().count() > 80 {
        return Err(BrowserError::InvalidRequest(
            "invalid display_name".to_string(),
        ));
    }
    if extension_id.len() != 32
        || !extension_id
            .bytes()
            .all(|byte| (b'a'..=b'p').contains(&byte))
    {
        return Err(BrowserError::InvalidRequest(
            "invalid Chrome extension id".to_string(),
        ));
    }
    if public_key.len() != 32 {
        return Err(BrowserError::InvalidRequest(
            "invalid Ed25519 public key".to_string(),
        ));
    }
    Ok(())
}

fn validate_observation(observation: &CatalogObservation) -> Result<()> {
    if observation.tab_id < 0
        || observation.document_id.is_empty()
        || observation.catalog_revision < 1
    {
        return Err(BrowserError::InvalidRequest(
            "invalid document identity".to_string(),
        ));
    }
    if observation.tools.len() > 64 {
        return Err(BrowserError::InvalidRequest(
            "catalog exceeds 64 tools".to_string(),
        ));
    }
    if observation.document_id.len() > 256
        || observation.origin.len() > 2_048
        || observation.sanitized_path.len() > 2_048
        || exceeds_units(&observation.page_title, MAX_TITLE_UNITS)
        || observation.catalog_fingerprint.len() > MAX_CATALOG_BYTES
        || observation.tools.iter().any(|tool| {
            tool.name.is_empty()
                || exceeds_units(&tool.name, MAX_TOOL_NAME_UNITS)
                || exceeds_units(&tool.description, MAX_TOOL_DESCRIPTION_UNITS)
                || tool.title.len() > 1_024
                || tool.origin.len() > 1_024
                || json_depth(&tool.input_schema) > MAX_JSON_DEPTH
                || json_depth(&tool.annotations) > MAX_JSON_DEPTH
        })
        || serde_json::to_vec(&observation.tools)?.len() > MAX_CATALOG_BYTES
        || serde_json::to_vec(observation)?.len() > MAX_OBSERVATION_BYTES
    {
        return Err(BrowserError::InvalidRequest(
            "catalog metadata exceeds protocol bounds".to_string(),
        ));
    }
    if !observation.origin.starts_with("http://") && !observation.origin.starts_with("https://") {
        return Err(BrowserError::InvalidRequest(
            "invalid observed origin".to_string(),
        ));
    }
    Ok(())
}

fn exceeds_units(text: &str, limit: usize) -> bool {
    text.encode_utf16().nth(limit).is_some()
}

/// Levels below `value`, counted as the extension counts them: the root is zero.
fn json_depth(value: &serde_json::Value) -> usize {
    match value {
        serde_json::Value::Array(values) => values.iter().map(|item| 1 + json_depth(item)).max(),
        serde_json::Value::Object(values) => values.values().map(|item| 1 + json_depth(item)).max(),
        _ => None,
    }
    .unwrap_or(0)
}

fn pairing_row(connection: &Connection, id: &str) -> Result<Option<PairingRequest>> {
    connection
        .query_row(
            "SELECT id,display_name,extension_id,public_key,status,expires_at,browser_id FROM browser_pairing_requests WHERE id=?1",
            [id],
            map_pairing,
        )
        .optional()
        .map_err(Into::into)
}

fn map_challenge(row: &rusqlite::Row<'_>) -> rusqlite::Result<AuthChallenge> {
    Ok(AuthChallenge {
        id: row.get(0)?,
        browser_id: row.get(1)?,
        nonce: row.get(2)?,
        expires_at: row.get(3)?,
    })
}

fn map_pairing(row: &rusqlite::Row<'_>) -> rusqlite::Result<PairingRequest> {
    let status: String = row.get(4)?;
    let status = PairingStatus::parse(&status).map_err(|error| {
        rusqlite::Error::FromSqlConversionFailure(4, rusqlite::types::Type::Text, Box::new(error))
    })?;
    Ok(PairingRequest {
        id: row.get(0)?,
        display_name: row.get(1)?,
        extension_id: row.get(2)?,
        public_key: row.get(3)?,
        status,
        expires_at: row.get(5)?,
        browser_id: row.get(6)?,
    })
}

fn map_browser(row: &rusqlite::Row<'_>) -> rusqlite::Result<BrowserRecord> {
    Ok(BrowserRecord {
        id: row.get(0)?,
        display_name: row.get(1)?,
        extension_id: row.get(2)?,
        public_key: row.get(3)?,
        paired_at: row.get(4)?,
        last_seen_at: row.get(5)?,
        revoked_at: row.get(6)?,
    })
}

fn derive_pairing_fingerprint(id: &str, extension_id: &str, public_key: &[u8]) -> String {
    let mut digest = Sha256::new();
    digest.update(b"labby-browser-pairing-fingerprint-v1");
    for field in [id.as_bytes(), extension_id.as_bytes(), public_key] {
        digest.update((field.len() as u64).to_le_bytes());
        digest.update(field);
    }
    let digest = digest.finalize();
    format!(
        "{:02X}{:02X}{:02X}{:02X}{:02X}{:02X}",
        digest[0], digest[1], digest[2], digest[3], digest[4], digest[5]
    )
}

pub(crate) fn digest_catalog(
    revision: i64,
    origin: &str,
    fingerprint: &str,
    catalog: &str,
) -> String {
    let mut digest = Sha256::new();
    digest.update(revision.to_le_bytes());
    for field in [origin, fingerprint, catalog] {
        digest.update((field.len() as u64).to_le_bytes());
        digest.update(field.as_bytes());
    }
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(digest.finalize())
}

fn map_session(row: &rusqlite::Row<'_>) -> rusqlite::Result<DocumentSession> {
    let catalog: String = row.get(9)?;
    let origin: String = row.get(4)?;
    let revision: i64 = row.get(7)?;
    let fingerprint: String = row.get(8)?;
    let catalog_digest = digest_catalog(revision, &origin, &fingerprint, &catalog);
    let tools = serde_json::from_str(&catalog).map_err(|error| {
        rusqlite::Error::FromSqlConversionFailure(9, rusqlite::types::Type::Text, Box::new(error))
    })?;
    Ok(DocumentSession {
        id: row.get(0)?,
        browser_id: row.get(1)?,
        tab_id: row.get(2)?,
        document_id: row.get(3)?,
        origin: row.get(4)?,
        sanitized_path: row.get(5)?,
        page_title: row.get(6)?,
        catalog_revision: row.get(7)?,
        catalog_fingerprint: row.get(8)?,
        catalog_digest,
        tools,
        enabled: row.get(10)?,
        status: row.get(11)?,
        last_seen_at: row.get(12)?,
    })
}

fn map_session_summary(row: &rusqlite::Row<'_>) -> rusqlite::Result<DocumentSessionSummary> {
    let fingerprint = row.get_ref(8)?.as_str()?;
    let catalog_fingerprint = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .encode(Sha256::digest(fingerprint.as_bytes()));
    Ok(DocumentSessionSummary {
        id: row.get(0)?,
        browser_id: row.get(1)?,
        tab_id: row.get(2)?,
        document_id: row.get(3)?,
        origin: row.get(4)?,
        sanitized_path: row.get(5)?,
        page_title: row.get(6)?,
        catalog_revision: row.get(7)?,
        catalog_fingerprint,
        tool_count: usize::try_from(row.get::<_, i64>(9)?).unwrap_or(usize::MAX),
        enabled: row.get(10)?,
        status: row.get(11)?,
        last_seen_at: row.get(12)?,
    })
}

fn encode_session_cursor(connected_at: i64, id: &str) -> String {
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(format!("{connected_at}\n{id}"))
}

fn decode_session_cursor(cursor: &str) -> Result<(i64, String)> {
    let bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(cursor)
        .map_err(|_| BrowserError::InvalidRequest("invalid session cursor".to_string()))?;
    let value = String::from_utf8(bytes)
        .map_err(|_| BrowserError::InvalidRequest("invalid session cursor".to_string()))?;
    let (seen, id) = value
        .split_once('\n')
        .ok_or_else(|| BrowserError::InvalidRequest("invalid session cursor".to_string()))?;
    let seen = seen
        .parse()
        .map_err(|_| BrowserError::InvalidRequest("invalid session cursor".to_string()))?;
    if id.is_empty() {
        return Err(BrowserError::InvalidRequest(
            "invalid session cursor".to_string(),
        ));
    }
    Ok((seen, id.to_string()))
}

fn migrate(connection: &Connection) -> Result<()> {
    connection.execute_batch("BEGIN IMMEDIATE")?;
    let result = (|| -> Result<()> {
        connection.execute_batch(
        "
        CREATE TABLE IF NOT EXISTS browser_meta(key TEXT PRIMARY KEY,value TEXT NOT NULL);
        INSERT INTO browser_meta(key,value) VALUES('schema_version','0') ON CONFLICT(key) DO NOTHING;
        "
    )?;
        let version_text: String = connection.query_row(
            "SELECT value FROM browser_meta WHERE key='schema_version'",
            [],
            |row| row.get(0),
        )?;
        let version: i64 = version_text.parse().map_err(|_| {
            BrowserError::InvalidRequest(
                "browser database has an invalid schema version".to_string(),
            )
        })?;
        if version > CURRENT_SCHEMA_VERSION {
            return Err(BrowserError::InvalidRequest(format!(
                "browser database schema version {version} is newer than supported version {CURRENT_SCHEMA_VERSION}"
            )));
        }
        if version < 0 {
            return Err(BrowserError::InvalidRequest(
                "browser database has an invalid schema version".to_string(),
            ));
        }
        if version == 0 {
            connection.execute_batch(
        "
        CREATE TABLE IF NOT EXISTS browsers(
          id TEXT PRIMARY KEY,display_name TEXT NOT NULL,extension_id TEXT NOT NULL,
          public_key BLOB NOT NULL,paired_at INTEGER NOT NULL,last_seen_at INTEGER,revoked_at INTEGER
        );
        CREATE UNIQUE INDEX IF NOT EXISTS browsers_active_extension ON browsers(extension_id) WHERE revoked_at IS NULL;
        CREATE TABLE IF NOT EXISTS browser_pairing_requests(
          id TEXT PRIMARY KEY,display_name TEXT NOT NULL,extension_id TEXT NOT NULL,
          public_key BLOB NOT NULL,status TEXT NOT NULL CHECK(status IN ('pending','approved','rejected','expired')),
          expires_at INTEGER NOT NULL,resolved_at INTEGER,browser_id TEXT REFERENCES browsers(id),created_at INTEGER NOT NULL
        );
        CREATE INDEX IF NOT EXISTS browser_pairing_status_expiry ON browser_pairing_requests(status,expires_at);
        CREATE UNIQUE INDEX IF NOT EXISTS browser_pairing_active_extension ON browser_pairing_requests(extension_id) WHERE status='pending';
        CREATE TABLE IF NOT EXISTS browser_auth_challenges(
          id TEXT PRIMARY KEY,browser_id TEXT NOT NULL REFERENCES browsers(id) ON DELETE CASCADE,
          nonce BLOB NOT NULL,expires_at INTEGER NOT NULL,used_at INTEGER,created_at INTEGER NOT NULL
        );
        CREATE TABLE IF NOT EXISTS document_sessions(
          id TEXT PRIMARY KEY,browser_id TEXT NOT NULL REFERENCES browsers(id) ON DELETE CASCADE,
          tab_id INTEGER NOT NULL,document_id TEXT NOT NULL,origin TEXT NOT NULL,sanitized_path TEXT NOT NULL,
          page_title TEXT NOT NULL,catalog_revision INTEGER NOT NULL,catalog_fingerprint TEXT NOT NULL,
          catalog_json TEXT NOT NULL,status TEXT NOT NULL CHECK(status IN ('active','replaced','closed')),
          enabled INTEGER NOT NULL DEFAULT 0,connected_at INTEGER NOT NULL,last_seen_at INTEGER NOT NULL,
          UNIQUE(browser_id,tab_id,document_id)
        );
        CREATE TABLE IF NOT EXISTS invocation_audits(
          id TEXT PRIMARY KEY,browser_id TEXT,session_id TEXT,tool_name TEXT NOT NULL,
          catalog_revision INTEGER NOT NULL,outcome TEXT NOT NULL CHECK(outcome IN ('started','succeeded','failed','abandoned')),
          error_kind TEXT,duration_ms INTEGER NOT NULL,created_at INTEGER NOT NULL
        );
        ",
        )?;
            connection.execute(
                "UPDATE browser_meta SET value=?1 WHERE key='schema_version'",
                [1_i64],
            )?;
        }
        if version <= 1 {
            connection.execute_batch(
            "CREATE INDEX IF NOT EXISTS document_sessions_page ON document_sessions(last_seen_at DESC,id DESC);",
        )?;
            connection.execute(
                "UPDATE browser_meta SET value=?1 WHERE key='schema_version'",
                [2_i64],
            )?;
        }
        if version <= 2 {
            connection.execute_batch(
                "CREATE INDEX IF NOT EXISTS document_sessions_connected_page ON document_sessions(connected_at DESC,id DESC);",
            )?;
            connection.execute(
                "UPDATE browser_meta SET value=?1 WHERE key='schema_version'",
                [3_i64],
            )?;
        }
        if version <= 3 {
            // v3 keyed active identities by extension id. The same Ed25519 key
            // could therefore appear under multiple extension ids. Such rows
            // are ambiguous under v4's credential identity model, so migrate
            // fail-closed: preserve history but revoke every duplicated active
            // credential and expire every duplicated pending approval target.
            let migration_now = now_seconds()?;
            connection.execute(
                "UPDATE document_sessions SET enabled=0,status='closed',last_seen_at=?1                  WHERE status='active' AND browser_id IN (                   SELECT id FROM browsers WHERE revoked_at IS NULL AND public_key IN (                     SELECT public_key FROM browsers WHERE revoked_at IS NULL GROUP BY public_key HAVING COUNT(*)>1                   )                 )",
                params![migration_now],
            )?;
            connection.execute(
                "UPDATE browser_auth_challenges SET used_at=?1                  WHERE used_at IS NULL AND browser_id IN (                   SELECT id FROM browsers WHERE revoked_at IS NULL AND public_key IN (                     SELECT public_key FROM browsers WHERE revoked_at IS NULL GROUP BY public_key HAVING COUNT(*)>1                   )                 )",
                params![migration_now],
            )?;
            connection.execute(
                "UPDATE browsers SET revoked_at=?1 WHERE revoked_at IS NULL AND public_key IN (                   SELECT public_key FROM browsers WHERE revoked_at IS NULL GROUP BY public_key HAVING COUNT(*)>1                 )",
                params![migration_now],
            )?;
            connection.execute(
                "UPDATE browser_pairing_requests SET status='expired',resolved_at=?1                  WHERE status='pending' AND public_key IN (                   SELECT public_key FROM browser_pairing_requests WHERE status='pending' GROUP BY public_key HAVING COUNT(*)>1                 )",
                params![migration_now],
            )?;
            connection.execute_batch(
                "DROP INDEX IF EXISTS browsers_active_extension;
                 DROP INDEX IF EXISTS browser_pairing_active_extension;
                 CREATE UNIQUE INDEX IF NOT EXISTS browsers_active_public_key ON browsers(public_key) WHERE revoked_at IS NULL;
                 CREATE UNIQUE INDEX IF NOT EXISTS browser_pairing_active_public_key ON browser_pairing_requests(public_key) WHERE status='pending';",
            )?;
            connection.execute(
                "UPDATE browser_meta SET value=?1 WHERE key='schema_version'",
                [CURRENT_SCHEMA_VERSION],
            )?;
        }
        connection.execute(
        "UPDATE invocation_audits SET outcome='abandoned',error_kind='process_restarted' WHERE outcome='started'",
        [],
    )?;
        Ok(())
    })();
    match result {
        Ok(()) => {
            connection.execute_batch("COMMIT")?;
            Ok(())
        }
        Err(error) => {
            drop(connection.execute_batch("ROLLBACK"));
            Err(error)
        }
    }
}

/// Decode a base64url public key for pairing adapters.
pub(crate) fn decode_public_key(value: &str) -> Result<Vec<u8>> {
    base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(value)
        .map_err(|_| BrowserError::InvalidRequest("invalid public_key encoding".to_string()))
}

/// A starting child process holds copies of this process's open files, storage
/// locks included, until it runs its own program. A test directory therefore
/// keeps process starts out while it exists: otherwise a store that a test just
/// closed could still look owned.
#[cfg(test)]
static PROCESS_START: std::sync::RwLock<()> = std::sync::RwLock::new(());

/// Private directory for on-disk store tests.
#[cfg(test)]
pub(crate) struct PrivateTestDirectory {
    directory: tempfile::TempDir,
    _no_process_start: std::sync::RwLockReadGuard<'static, ()>,
}

#[cfg(test)]
impl PrivateTestDirectory {
    pub(crate) fn path(&self) -> &Path {
        self.directory.path()
    }
}

#[cfg(test)]
pub(crate) fn private_test_directory() -> PrivateTestDirectory {
    PrivateTestDirectory {
        directory: unguarded_test_directory(),
        _no_process_start: PROCESS_START.read().unwrap(),
    }
}

/// Start a process while no [`PrivateTestDirectory`] exists. The caller must not
/// hold one itself, so it uses [`unguarded_test_directory`].
#[cfg(test)]
fn start_test_process(command: &mut std::process::Command) -> std::process::Child {
    loop {
        // Never queue for the lock: a waiting writer would block a test that
        // needs a second directory.
        if let Ok(_guard) = PROCESS_START.try_write() {
            return command.spawn().unwrap();
        }
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
}

#[cfg(test)]
fn unguarded_test_directory() -> tempfile::TempDir {
    let directory = tempfile::tempdir().unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(directory.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    #[cfg(windows)]
    storage::protect_new_windows_directory(directory.path()).unwrap();
    directory
}

#[cfg(test)]
#[path = "store/tool_identity_tests.rs"]
mod tool_identity_tests;

#[cfg(test)]
mod tests {
    use super::*;

    fn extension_id() -> &'static str {
        "abcdefghijklmnopabcdefghijklmnop"
    }

    #[test]
    fn abandoned_preallocated_audit_is_not_reopened_by_late_begin() {
        let store = BlockingStore::memory().unwrap();
        store
            .abandon_invocation("audit", "browser", 1, "doc", "tool", 1, 7)
            .unwrap();
        store
            .begin_invocation("audit", "browser", 1, "doc", "tool", 1)
            .unwrap();
        let connection = store.lock().unwrap();
        let terminal: (String, Option<String>, i64) = connection
            .query_row(
                "SELECT outcome,error_kind,duration_ms FROM invocation_audits WHERE id='audit'",
                [],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .unwrap();
        assert_eq!(
            terminal,
            ("abandoned".into(), Some("caller_cancelled".into()), 7)
        );
    }

    #[test]
    fn pairing_is_single_use_and_creates_browser() {
        let store = BlockingStore::memory().unwrap();
        let request = store
            .request_pairing("Chrome", extension_id(), vec![7; 32])
            .unwrap();
        assert_eq!(request.status, PairingStatus::Pending);
        let browser = store
            .approve_pairing(&request.id, &request.pairing_fingerprint())
            .unwrap();
        assert_eq!(browser.extension_id, extension_id());
        assert!(
            store
                .approve_pairing(&request.id, &request.pairing_fingerprint())
                .is_err()
        );
    }

    #[test]
    fn pairing_approval_requires_the_extension_fingerprint() {
        let store = BlockingStore::memory().unwrap();
        let request = store
            .request_pairing("Chrome", extension_id(), vec![7; 32])
            .unwrap();
        let fingerprint = request.pairing_fingerprint();
        assert_eq!(fingerprint.len(), 12);
        assert!(fingerprint.bytes().all(|byte| byte.is_ascii_hexdigit()));

        let error = store
            .approve_pairing(&request.id, "000000000000")
            .unwrap_err();
        assert_eq!(error.kind(), "invalid_request");
        assert_eq!(store.pending_pairings().unwrap().len(), 1);

        let browser = store
            .approve_pairing(&request.id, &fingerprint.to_ascii_lowercase())
            .unwrap();
        assert_eq!(browser.extension_id, extension_id());
    }

    #[test]
    fn pairing_retry_reuses_the_pending_slot_for_the_same_key() {
        let store = BlockingStore::memory().unwrap();
        let first = store
            .request_pairing("Chrome", extension_id(), vec![7; 32])
            .unwrap();
        let shortened_expiry = first.expires_at - 30;
        store
            .lock()
            .unwrap()
            .execute(
                "UPDATE browser_pairing_requests SET expires_at=?1 WHERE id=?2",
                params![shortened_expiry, first.id],
            )
            .unwrap();
        let retried = store
            .request_pairing("Chrome renamed", extension_id(), vec![7; 32])
            .unwrap();
        assert_eq!(retried.id, first.id);
        assert_eq!(retried.display_name, "Chrome");
        assert_eq!(retried.public_key, vec![7; 32]);
        assert_eq!(retried.expires_at, shortened_expiry);
        assert_eq!(store.pending_pairings().unwrap().len(), 1);
    }

    #[test]
    fn distinct_browser_keys_can_pair_concurrently_under_one_extension_id() {
        let store = BlockingStore::memory().unwrap();
        let first = store
            .request_pairing("Chrome one", extension_id(), vec![7; 32])
            .unwrap();
        let second = store
            .request_pairing("Chrome two", extension_id(), vec![8; 32])
            .unwrap();

        assert_ne!(second.id, first.id);
        let pending = store.pending_pairings().unwrap();
        assert_eq!(pending.len(), 2);
        assert!(
            pending
                .iter()
                .any(|pairing| pairing.public_key == vec![7; 32])
        );
        assert!(
            pending
                .iter()
                .any(|pairing| pairing.public_key == vec![8; 32])
        );
    }

    #[test]
    fn re_pairing_one_browser_key_does_not_revoke_another_installation() {
        let store = BlockingStore::memory().unwrap();
        let first_pairing = store
            .request_pairing("Chrome one", extension_id(), vec![7; 32])
            .unwrap();
        let first = store
            .approve_pairing(&first_pairing.id, &first_pairing.pairing_fingerprint())
            .unwrap();
        let second_pairing = store
            .request_pairing("Chrome two", extension_id(), vec![8; 32])
            .unwrap();
        let second = store
            .approve_pairing(&second_pairing.id, &second_pairing.pairing_fingerprint())
            .unwrap();
        assert!(
            store
                .browser(&first.id)
                .unwrap()
                .unwrap()
                .revoked_at
                .is_none()
        );
        assert!(
            store
                .browser(&second.id)
                .unwrap()
                .unwrap()
                .revoked_at
                .is_none()
        );

        let replacement_pairing = store
            .request_pairing("Chrome one replacement", extension_id(), vec![7; 32])
            .unwrap();
        let replacement = store
            .approve_pairing(
                &replacement_pairing.id,
                &replacement_pairing.pairing_fingerprint(),
            )
            .unwrap();
        assert!(
            store
                .browser(&first.id)
                .unwrap()
                .unwrap()
                .revoked_at
                .is_some()
        );
        assert!(
            store
                .browser(&second.id)
                .unwrap()
                .unwrap()
                .revoked_at
                .is_none()
        );
        assert!(
            store
                .browser(&replacement.id)
                .unwrap()
                .unwrap()
                .revoked_at
                .is_none()
        );
    }

    #[test]
    fn pending_pairing_capacity_is_bounded() {
        let store = BlockingStore::memory().unwrap();
        for index in 0..MAX_PENDING_PAIRINGS as u8 {
            store
                .request_pairing("Chrome", extension_id(), vec![index; 32])
                .unwrap();
        }
        let error = store
            .request_pairing(
                "One too many",
                extension_id(),
                vec![MAX_PENDING_PAIRINGS as u8; 32],
            )
            .unwrap_err();
        assert_eq!(error.kind(), "server_busy");
        assert_eq!(
            store.pending_pairings().unwrap().len(),
            MAX_PENDING_PAIRINGS as usize
        );
    }

    #[test]
    fn auth_challenge_reaps_old_rows_and_reuses_one_browser_pending_challenge() {
        let store = BlockingStore::memory().unwrap();
        let request = store
            .request_pairing("Chrome", extension_id(), vec![7; 32])
            .unwrap();
        let browser = store
            .approve_pairing(&request.id, &request.pairing_fingerprint())
            .unwrap();

        let used = store.create_challenge(&browser.id).unwrap();
        store.take_challenge(&used.id).unwrap();
        let expired = store.create_challenge(&browser.id).unwrap();
        store
            .lock()
            .unwrap()
            .execute(
                "UPDATE browser_auth_challenges SET expires_at=0 WHERE id=?1",
                params![expired.id],
            )
            .unwrap();

        let live = store.create_challenge(&browser.id).unwrap();
        let reused = store.create_challenge(&browser.id).unwrap();
        assert_eq!(reused.id, live.id);
        assert_eq!(reused.browser_id, live.browser_id);
        assert_eq!(reused.nonce, live.nonce);
        let peeked = store.challenge(&live.id).unwrap();
        assert_eq!(peeked.id, live.id);
        let consumed = store.take_challenge(&live.id).unwrap();
        assert_eq!(consumed.id, live.id);
        assert_eq!(
            store.take_challenge(&live.id).unwrap_err().kind(),
            "auth_failed"
        );
        let remaining: i64 = store
            .lock()
            .unwrap()
            .query_row("SELECT COUNT(*) FROM browser_auth_challenges", [], |row| {
                row.get(0)
            })
            .unwrap();
        assert_eq!(remaining, 1);
    }

    #[test]
    fn auth_challenge_capacity_is_bounded_across_distinct_browsers() {
        let store = BlockingStore::memory().unwrap();
        for index in 0..MAX_PENDING_AUTH_CHALLENGES {
            let key = vec![index as u8; 32];
            let request = store
                .request_pairing("Chrome", extension_id(), key)
                .unwrap();
            let browser = store
                .approve_pairing(&request.id, &request.pairing_fingerprint())
                .unwrap();
            store.create_challenge(&browser.id).unwrap();
        }
        let key = vec![MAX_PENDING_AUTH_CHALLENGES as u8; 32];
        let request = store
            .request_pairing("One too many", extension_id(), key)
            .unwrap();
        let browser = store
            .approve_pairing(&request.id, &request.pairing_fingerprint())
            .unwrap();
        let error = store.create_challenge(&browser.id).unwrap_err();
        assert_eq!(error.kind(), "server_busy");
        let pending: i64 = store
            .lock()
            .unwrap()
            .query_row(
                "SELECT COUNT(*) FROM browser_auth_challenges WHERE used_at IS NULL",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(pending, MAX_PENDING_AUTH_CHALLENGES);
    }

    #[test]
    fn rejects_oversized_catalog() {
        let store = BlockingStore::memory().unwrap();
        let request = store
            .request_pairing("Chrome", extension_id(), vec![7; 32])
            .unwrap();
        let browser = store
            .approve_pairing(&request.id, &request.pairing_fingerprint())
            .unwrap();
        let observation = CatalogObservation {
            tab_id: 1,
            document_id: "doc".into(),
            origin: "https://example.com".into(),
            sanitized_path: "/".into(),
            page_title: "Example".into(),
            catalog_revision: 1,
            catalog_fingerprint: "fingerprint".into(),
            tools: (0..65)
                .map(|index| crate::protocol::ToolDescriptor {
                    name: format!("tool-{index}"),
                    title: String::new(),
                    description: String::new(),
                    input_schema: serde_json::json!({"type":"object"}),
                    annotations: serde_json::Value::Null,
                    origin: String::new(),
                })
                .collect(),
        };
        assert_eq!(
            store.observe(&browser.id, &observation).unwrap_err().kind(),
            "invalid_request"
        );
        let mut oversized = observation;
        oversized.tools.truncate(1);
        oversized.tools[0].description = "x".repeat(8_193);
        assert_eq!(
            store.observe(&browser.id, &oversized).unwrap_err().kind(),
            "invalid_request"
        );
    }

    #[test]
    fn accepts_everything_the_extension_is_allowed_to_send() {
        let store = BlockingStore::memory().unwrap();
        let request = store
            .request_pairing("Chrome", extension_id(), vec![7; 32])
            .unwrap();
        let browser = store
            .approve_pairing(&request.id, &request.pairing_fingerprint())
            .unwrap();
        // A leaf 32 levels down, the extension's own depth limit.
        let deep = (0..32).fold(serde_json::json!("leaf"), |inner, _| {
            serde_json::json!([inner])
        });
        let mut observation = CatalogObservation {
            tab_id: 1,
            document_id: "doc".into(),
            origin: "https://example.com".into(),
            sanitized_path: "/".into(),
            // 200 and 128 UTF-16 units are the extension's cuts.
            page_title: "\u{4f60}".repeat(200),
            catalog_revision: 1,
            catalog_fingerprint: "a".repeat(64),
            tools: vec![crate::protocol::ToolDescriptor {
                title: String::new(),
                origin: String::new(),
                name: "\u{4f60}".repeat(128),
                description: "\u{4f60}".repeat(1_000),
                input_schema: deep.clone(),
                annotations: serde_json::Value::Null,
            }],
        };
        store.observe(&browser.id, &observation).unwrap();

        // A catalog just under the byte limit is not pushed over it by its envelope.
        observation.tools[0].input_schema = serde_json::json!({
            "description": "x".repeat(MAX_CATALOG_BYTES - 4_096)
        });
        store.observe(&browser.id, &observation).unwrap();

        for refused in [
            CatalogObservation {
                page_title: "\u{4f60}".repeat(MAX_TITLE_UNITS + 1),
                ..observation.clone()
            },
            CatalogObservation {
                tools: vec![crate::protocol::ToolDescriptor {
                    input_schema: serde_json::json!([deep]),
                    ..observation.tools[0].clone()
                }],
                ..observation.clone()
            },
            CatalogObservation {
                tools: vec![observation.tools[0].clone(), observation.tools[0].clone()],
                ..observation.clone()
            },
        ] {
            assert_eq!(
                store.observe(&browser.id, &refused).unwrap_err().kind(),
                "invalid_request"
            );
        }
    }

    #[test]
    fn revocation_closes_and_disables_active_sessions() {
        let store = BlockingStore::memory().unwrap();
        let request = store
            .request_pairing("Chrome", extension_id(), vec![7; 32])
            .unwrap();
        let browser = store
            .approve_pairing(&request.id, &request.pairing_fingerprint())
            .unwrap();
        store
            .observe(
                &browser.id,
                &CatalogObservation {
                    tab_id: 1,
                    document_id: "doc".into(),
                    origin: "https://example.com".into(),
                    sanitized_path: "/".into(),
                    page_title: "Example".into(),
                    catalog_revision: 1,
                    catalog_fingerprint: "hash".into(),
                    tools: vec![crate::protocol::ToolDescriptor {
                        name: "search".into(),
                        title: String::new(),
                        description: String::new(),
                        input_schema: serde_json::json!({"type":"object"}),
                        annotations: serde_json::Value::Null,
                        origin: String::new(),
                    }],
                },
            )
            .unwrap();
        let session = store.sessions(None, None).unwrap().sessions.remove(0);
        store
            .set_session_enabled(
                &session.id,
                true,
                &store.session(&session.id).unwrap().catalog_digest,
            )
            .unwrap();

        let revoked = store.revoke_browser(&browser.id).unwrap();
        assert!(revoked.revoked_at.is_some());
        let session = store.sessions(None, None).unwrap().sessions.remove(0);
        assert!(!session.enabled);
        assert_eq!(session.status, "closed");
    }

    #[test]
    fn catalog_change_revokes_exact_session_consent() {
        let store = BlockingStore::memory().unwrap();
        let request = store
            .request_pairing("Chrome", extension_id(), vec![7; 32])
            .unwrap();
        let browser = store
            .approve_pairing(&request.id, &request.pairing_fingerprint())
            .unwrap();
        let mut observation = CatalogObservation {
            tab_id: 1,
            document_id: "doc".into(),
            origin: "https://example.com".into(),
            sanitized_path: "/".into(),
            page_title: "Example".into(),
            catalog_revision: 1,
            catalog_fingerprint: "one".into(),
            tools: vec![crate::protocol::ToolDescriptor {
                name: "search".into(),
                title: String::new(),
                description: String::new(),
                input_schema: serde_json::json!({"type":"object"}),
                annotations: serde_json::Value::Null,
                origin: String::new(),
            }],
        };
        store.observe(&browser.id, &observation).unwrap();
        let session = store.sessions(None, None).unwrap().sessions.remove(0);
        store
            .set_session_enabled(
                &session.id,
                true,
                &store.session(&session.id).unwrap().catalog_digest,
            )
            .unwrap();
        observation.catalog_revision = 2;
        observation.catalog_fingerprint = "two".into();
        store.observe(&browser.id, &observation).unwrap();
        let changed = store.sessions(None, None).unwrap().sessions.remove(0);
        assert!(!changed.enabled);
        assert_eq!(
            store
                .validate_call(&browser.id, 1, "doc", 2, "old-digest", "search")
                .unwrap_err()
                .kind(),
            "stale_document"
        );
        let reviewed = store.session(&changed.id).unwrap();
        store
            .set_session_enabled(&reviewed.id, true, &reviewed.catalog_digest)
            .unwrap();
        observation.tools[0].input_schema =
            serde_json::json!({"type":"object", "required":["new"]});
        store.observe(&browser.id, &observation).unwrap();
        let replacement = store.session(&reviewed.id).unwrap();
        assert!(!replacement.enabled);
        assert_ne!(replacement.catalog_digest, reviewed.catalog_digest);
        assert!(matches!(
            store.set_session_enabled(&reviewed.id, true, &reviewed.catalog_digest),
            Err(BrowserError::StaleDocument)
        ));
        store
            .set_session_enabled(&replacement.id, true, &replacement.catalog_digest)
            .unwrap();
        assert!(matches!(
            store.validate_call(&browser.id, 1, "doc", 2, &reviewed.catalog_digest, "search"),
            Err(BrowserError::StaleDocument)
        ));
        store
            .validate_call(
                &browser.id,
                1,
                "doc",
                2,
                &replacement.catalog_digest,
                "search",
            )
            .unwrap();
    }

    #[test]
    fn durable_identity_and_revocation_survive_reopen() {
        let directory = private_test_directory();
        let path = directory.path().join("browser.sqlite3");
        let browser_id = {
            let store = BlockingStore::open(path.clone()).unwrap();
            let request = store
                .request_pairing("Chrome", extension_id(), vec![7; 32])
                .unwrap();
            let browser = store
                .approve_pairing(&request.id, &request.pairing_fingerprint())
                .unwrap();
            store.revoke_browser(&browser.id).unwrap();
            browser.id
        };
        let reopened = BlockingStore::open(path).unwrap();
        assert!(
            reopened
                .browser(&browser_id)
                .unwrap()
                .unwrap()
                .revoked_at
                .is_some()
        );
        assert_eq!(
            reopened.pending_pairings().unwrap(),
            Vec::<PairingRequest>::new()
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn blocking_store_contention_does_not_starve_tokio_workers() {
        let store = Store::memory().await.unwrap();
        assert_eq!(store.permits.available_permits(), 1);
        let inner = Arc::clone(&store.inner);
        let (locked_tx, locked_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let blocker = tokio::task::spawn_blocking(move || {
            let _connection = inner.connection.lock().unwrap();
            locked_tx.send(()).unwrap();
            release_rx.recv().unwrap();
        });
        locked_rx.recv().unwrap();
        let blocked_query = tokio::spawn({
            let store = store.clone();
            async move { store.browsers().await }
        });
        tokio::time::timeout(std::time::Duration::from_millis(100), async {
            while store.permits.available_permits() != 0 {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        tokio::time::timeout(std::time::Duration::from_millis(100), async {
            tokio::task::yield_now().await;
        })
        .await
        .unwrap();
        release_tx.send(()).unwrap();
        blocker.await.unwrap();
        blocked_query.await.unwrap().unwrap();
    }

    #[tokio::test]
    async fn rejects_future_schema_without_changing_marker() {
        let directory = private_test_directory();
        let path = directory.path().join("browser.sqlite3");
        let connection = Connection::open(&path).unwrap();
        connection
            .execute_batch(
                "CREATE TABLE browser_meta(key TEXT PRIMARY KEY,value TEXT NOT NULL);\
             INSERT INTO browser_meta VALUES('schema_version','999');",
            )
            .unwrap();
        drop(connection);
        let opened = Store::open(&path).await;
        assert!(opened.is_err(), "future schema unexpectedly opened");
        let error = opened.err().unwrap();
        assert!(error.to_string().contains("newer than supported"));
        let marker: String = Connection::open(path)
            .unwrap()
            .query_row(
                "SELECT value FROM browser_meta WHERE key='schema_version'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(marker, "999");
    }

    #[tokio::test]
    async fn migrates_version_one_fixture_transactionally() {
        let directory = private_test_directory();
        let path = directory.path().join("browser.sqlite3");
        drop(Store::open(&path).await.unwrap());
        let connection = Connection::open(&path).unwrap();
        connection
            .execute_batch(
                "DROP INDEX document_sessions_page;\
             UPDATE browser_meta SET value='1' WHERE key='schema_version';",
            )
            .unwrap();
        drop(connection);
        drop(Store::open(&path).await.unwrap());
        let connection = Connection::open(path).unwrap();
        let marker: String = connection
            .query_row(
                "SELECT value FROM browser_meta WHERE key='schema_version'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        let index_count: i64 = connection.query_row(
            "SELECT count(*) FROM sqlite_master WHERE type='index' AND name='document_sessions_page'",
            [], |row| row.get(0),
        ).unwrap();
        assert_eq!(marker, CURRENT_SCHEMA_VERSION.to_string());
        assert_eq!(index_count, 1);
    }

    #[tokio::test]
    async fn migrates_extension_uniqueness_to_browser_credentials() {
        let directory = private_test_directory();
        let path = directory.path().join("browser.sqlite3");
        drop(Store::open(&path).await.unwrap());
        let connection = Connection::open(&path).unwrap();
        connection
            .execute_batch(
                "DROP INDEX browsers_active_public_key;
                 DROP INDEX browser_pairing_active_public_key;
                 CREATE UNIQUE INDEX browsers_active_extension ON browsers(extension_id) WHERE revoked_at IS NULL;
                 CREATE UNIQUE INDEX browser_pairing_active_extension ON browser_pairing_requests(extension_id) WHERE status='pending';
                 UPDATE browser_meta SET value='3' WHERE key='schema_version';",
            )
            .unwrap();
        drop(connection);

        drop(Store::open(&path).await.unwrap());
        let connection = Connection::open(path).unwrap();
        let marker: String = connection
            .query_row(
                "SELECT value FROM browser_meta WHERE key='schema_version'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        let old_indexes: i64 = connection
            .query_row(
                "SELECT count(*) FROM sqlite_master WHERE type='index' AND name IN ('browsers_active_extension','browser_pairing_active_extension')",
                [],
                |row| row.get(0),
            )
            .unwrap();
        let credential_indexes: i64 = connection
            .query_row(
                "SELECT count(*) FROM sqlite_master WHERE type='index' AND name IN ('browsers_active_public_key','browser_pairing_active_public_key')",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(marker, CURRENT_SCHEMA_VERSION.to_string());
        assert_eq!(old_indexes, 0);
        assert_eq!(credential_indexes, 2);
    }

    #[tokio::test]
    async fn migration_v4_revokes_ambiguous_duplicate_credentials() {
        let directory = private_test_directory();
        let path = directory.path().join("browser.sqlite3");
        drop(Store::open(&path).await.unwrap());
        let connection = Connection::open(&path).unwrap();
        connection
            .execute_batch(
                "DROP INDEX browsers_active_public_key;
                 DROP INDEX browser_pairing_active_public_key;
                 CREATE UNIQUE INDEX browsers_active_extension ON browsers(extension_id) WHERE revoked_at IS NULL;
                 CREATE UNIQUE INDEX browser_pairing_active_extension ON browser_pairing_requests(extension_id) WHERE status='pending';
                 UPDATE browser_meta SET value='3' WHERE key='schema_version';",
            )
            .unwrap();
        let key = vec![9_u8; 32];
        for (index, (browser_id, extension_id)) in [
            ("legacy-a", "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"),
            ("legacy-b", "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"),
        ]
        .into_iter()
        .enumerate()
        {
            let index = i64::try_from(index).unwrap();
            connection
                .execute(
                    "INSERT INTO browsers(id,display_name,extension_id,public_key,paired_at) VALUES(?1,?2,?3,?4,?5)",
                    params![browser_id, format!("Legacy {index}"), extension_id, key, index + 1],
                )
                .unwrap();
            connection
                .execute(
                    "INSERT INTO document_sessions(id,browser_id,tab_id,document_id,origin,sanitized_path,page_title,catalog_revision,catalog_fingerprint,catalog_json,status,enabled,connected_at,last_seen_at) VALUES(?1,?2,?3,?4,'https://example.com','/','Legacy',1,'fingerprint','[]','active',1,1,1)",
                    params![format!("session-{index}"), browser_id, index, format!("doc-{index}")],
                )
                .unwrap();
            connection
                .execute(
                    "INSERT INTO browser_auth_challenges(id,browser_id,nonce,expires_at,created_at) VALUES(?1,?2,?3,4000000000,1)",
                    params![format!("challenge-{index}"), browser_id, vec![index as u8; 16]],
                )
                .unwrap();
        }
        for (index, extension_id) in [
            "cccccccccccccccccccccccccccccccc",
            "dddddddddddddddddddddddddddddddd",
        ]
        .into_iter()
        .enumerate()
        {
            let created_at = i64::try_from(index).unwrap() + 2;
            connection
                .execute(
                    "INSERT INTO browser_pairing_requests(id,display_name,extension_id,public_key,status,expires_at,created_at) VALUES(?1,'Legacy pairing',?2,?3,'pending',4000000000,?4)",
                    params![format!("pairing-{index}"), extension_id, key, created_at],
                )
                .unwrap();
        }
        drop(connection);

        drop(Store::open(&path).await.unwrap());
        let connection = Connection::open(path).unwrap();
        let active: i64 = connection
            .query_row(
                "SELECT COUNT(*) FROM browsers WHERE public_key=?1 AND revoked_at IS NULL",
                params![key],
                |row| row.get(0),
            )
            .unwrap();
        let revoked: i64 = connection
            .query_row(
                "SELECT COUNT(*) FROM browsers WHERE public_key=?1 AND revoked_at IS NOT NULL",
                params![key],
                |row| row.get(0),
            )
            .unwrap();
        let closed_sessions: i64 = connection
            .query_row(
                "SELECT COUNT(*) FROM document_sessions WHERE browser_id IN ('legacy-a','legacy-b') AND status='closed' AND enabled=0",
                [],
                |row| row.get(0),
            )
            .unwrap();
        let live_challenges: i64 = connection
            .query_row(
                "SELECT COUNT(*) FROM browser_auth_challenges WHERE browser_id IN ('legacy-a','legacy-b') AND used_at IS NULL",
                [],
                |row| row.get(0),
            )
            .unwrap();
        let pending_pairings: i64 = connection
            .query_row(
                "SELECT COUNT(*) FROM browser_pairing_requests WHERE public_key=?1 AND status='pending'",
                params![key],
                |row| row.get(0),
            )
            .unwrap();
        let expired_pairings: i64 = connection
            .query_row(
                "SELECT COUNT(*) FROM browser_pairing_requests WHERE public_key=?1 AND status='expired' AND resolved_at IS NOT NULL",
                params![key],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(active, 0);
        assert_eq!(revoked, 2);
        assert_eq!(closed_sessions, 2);
        assert_eq!(live_challenges, 0);
        assert_eq!(pending_pairings, 0);
        assert_eq!(expired_pairings, 2);
    }

    #[tokio::test]
    async fn session_pages_are_bounded_stable_summaries_with_exact_detail() {
        let store = Store::memory().await.unwrap();
        let pairing = store
            .request_pairing("Chrome", extension_id(), vec![7; 32])
            .await
            .unwrap();
        let browser = store
            .approve_pairing(&pairing.id, &pairing.pairing_fingerprint())
            .await
            .unwrap();
        for tab_id in 0..5 {
            store
                .observe(
                    &browser.id,
                    &CatalogObservation {
                        tab_id,
                        document_id: format!("doc-{tab_id}"),
                        origin: "https://example.com".into(),
                        sanitized_path: "/".into(),
                        page_title: "Example".into(),
                        catalog_revision: 1,
                        // An extension may send its whole catalog here.
                        catalog_fingerprint: format!("{tab_id}{}", "page text".repeat(1_000)),
                        tools: vec![crate::protocol::ToolDescriptor {
                            name: "search".into(),
                            title: String::new(),
                            description: "large detail".repeat(100),
                            input_schema: serde_json::json!({"type":"object"}),
                            annotations: serde_json::Value::Null,
                            origin: String::new(),
                        }],
                    },
                )
                .await
                .unwrap();
        }
        let first = store.sessions(None, Some(2)).await.unwrap();
        assert_eq!(first.sessions.len(), 2);
        assert!(first.next_cursor.is_some());
        for session in &first.sessions {
            assert_eq!(session.catalog_fingerprint.len(), 43);
            assert!(!session.catalog_fingerprint.contains("page text"));
        }
        assert_ne!(
            first.sessions[0].catalog_fingerprint,
            first.sessions[1].catalog_fingerprint
        );
        assert!(serde_json::to_vec(&first).unwrap().len() < 4096);
        let all_ids = store
            .sessions(None, Some(100))
            .await
            .unwrap()
            .sessions
            .into_iter()
            .map(|session| session.id)
            .collect::<Vec<_>>();
        let refreshed_id = all_ids
            .iter()
            .find(|id| !first.sessions.iter().any(|session| &session.id == *id))
            .unwrap()
            .clone();
        store
            .call(move |store| {
                store.lock()?.execute(
                    "UPDATE document_sessions SET last_seen_at=last_seen_at+1000 WHERE id=?1",
                    [refreshed_id],
                )?;
                Ok(())
            })
            .await
            .unwrap();
        let second = store
            .sessions(first.next_cursor.as_deref(), Some(2))
            .await
            .unwrap();
        assert_eq!(second.sessions.len(), 2);
        assert!(
            first
                .sessions
                .iter()
                .all(|left| second.sessions.iter().all(|right| left.id != right.id))
        );
        let third = store
            .sessions(second.next_cursor.as_deref(), Some(2))
            .await
            .unwrap();
        let traversed = first
            .sessions
            .iter()
            .chain(&second.sessions)
            .chain(&third.sessions)
            .map(|session| session.id.as_str())
            .collect::<std::collections::BTreeSet<_>>();
        assert_eq!(traversed.len(), all_ids.len());
        assert!(all_ids.iter().all(|id| traversed.contains(id.as_str())));
        let detail = store.session(&first.sessions[0].id).await.unwrap();
        assert_eq!(detail.tools.len(), 1);
        assert!(detail.catalog_fingerprint.contains("page text"));
    }
}

//! Durable, caller-scoped notices piggybacked on Code Mode responses.
//!
//! This inbox is separate from operator notifications. A committed response lease
//! is not a receipt: messages remain retryable until acknowledged or expired.
use std::collections::{BTreeSet, HashMap};
use std::path::Path;
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

use super::agent_events::AlertKind;

pub(crate) const MAX_NOTICE_BATCH_BYTES: usize = 1024;
pub(crate) const MAX_ACKS: usize = 32;
const MAX_PENDING: i64 = 2_000;
const MAX_PER_RECIPIENT: i64 = 32;
/// Acknowledged notices, kept until they expire, count only here.
const MAX_KEPT: i64 = 4_000;
const MAX_KEPT_PER_RECIPIENT: i64 = 256;
const MAX_INBOXES: i64 = 2_000;
const MAX_BATCH: usize = 3;
/// The producer of alerts about Labby itself.
const ALERT_PRODUCER: &str = "labby.alerts";
/// Alerts that wait for one recipient; older ones only stay replayable.
const MAX_PENDING_ALERTS: i64 = 8;
/// Alerts one recipient can replay, and all recipients together. They are
/// counted apart from other notices, which alerts must never crowd out.
const MAX_ALERTS_PER_RECIPIENT: i64 = 32;
const MAX_ALERTS: i64 = 2_000;
/// A `next_attempt` that never comes: not for Code Mode results.
const NEVER: i64 = i64::MAX;
const MAX_ALERT_DATA_BYTES: usize = 8 * 1024;
const INBOX_TTL_MS: i64 = 30 * 24 * 60 * 60 * 1_000;
pub(crate) const SCHEMA_VERSION: i64 = 5;
const MAX_CONVERSATION_INBOXES_PER_ACTOR: i64 = 32;
const MESSAGE_INBOX_SCOPE: &str = "message_session";
pub(super) const MESSAGE_RETENTION_MS: i64 = 86_400_000;
mod schema;
const APPLICATION_ID: i64 = 0x4c4e_5446;
const DB_BUDGET: Duration = Duration::from_millis(250);

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub(crate) struct NoticeRecipient {
    pub actor: Option<String>,
    pub route: String,
    pub consumer: NoticeConsumer,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(crate) enum NoticeConsumer {
    Client {
        id: String,
        conversation: Option<String>,
    },
    Credential {
        id: String,
        conversation: Option<String>,
    },
    // Session is a server-generated random ID, never a restartable PID/counter.
    Stdio {
        session: String,
    },
    MessageSession {
        binding: String,
    },
}

impl NoticeRecipient {
    pub(crate) fn key(&self) -> Result<String, NoticeError> {
        let valid = bounded(&self.route, 512)
            && self.actor.as_ref().is_none_or(|v| bounded(v, 512))
            && match &self.consumer {
                NoticeConsumer::Client { id, conversation }
                | NoticeConsumer::Credential { id, conversation } => {
                    self.actor.is_some()
                        && bounded(id, 512)
                        && conversation.as_ref().is_none_or(|v| bounded(v, 128))
                }
                NoticeConsumer::Stdio { session } => bounded(session, 128),
                NoticeConsumer::MessageSession { binding } => {
                    self.actor.is_some() && bounded(binding, 128)
                }
            };
        if !valid {
            return Err(NoticeError::Invalid);
        }
        let encoded = serde_json::to_vec(self).map_err(|_| NoticeError::Invalid)?;
        Ok(hex::encode(Sha256::digest(encoded)))
    }

    pub(super) fn conversation_owner(&self) -> Option<String> {
        (self.scope() == "conversation_routing")
            .then(|| {
                self.actor
                    .as_ref()
                    .map(|actor| hex::encode(Sha256::digest(actor.as_bytes())))
            })
            .flatten()
    }

    pub(crate) fn scope(&self) -> &'static str {
        match &self.consumer {
            NoticeConsumer::Client {
                conversation: Some(_),
                ..
            }
            | NoticeConsumer::Credential {
                conversation: Some(_),
                ..
            } => "conversation_routing",
            NoticeConsumer::Client { .. } => "authenticated_client",
            NoticeConsumer::Credential { .. } => "authenticated_credential",
            NoticeConsumer::Stdio { .. } => "stdio_connection",
            NoticeConsumer::MessageSession { .. } => MESSAGE_INBOX_SCOPE,
        }
    }
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub(crate) enum NoticeLevel {
    Info,
    Warning,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub(crate) struct CodeModeNotice {
    pub id: String,
    pub source: String,
    pub level: NoticeLevel,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message_id: Option<String>,
    pub delivery_attempt: u32,
    pub expires_at_unix_ms: i64,
}

#[derive(Clone, Debug, Serialize)]
pub(crate) struct NoticeBatch {
    pub notifications: Vec<CodeModeNotice>,
    pub notifications_remaining: usize,
    pub notifications_are_advisory: bool,
}

#[derive(Clone, Debug, Serialize)]
pub(crate) struct InboxAddress {
    pub id: String,
    pub scope: String,
    pub expires_at_unix_ms: i64,
    pub delivery: &'static str,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PublishNotice {
    pub inbox_id: String,
    pub source: String,
    pub level: NoticeLevel,
    pub message: String,
    pub dedupe_key: String,
    #[serde(default = "default_ttl")]
    pub ttl_seconds: u32,
}
fn default_ttl() -> u32 {
    3_600
}

#[derive(Clone, Debug, Serialize)]
pub(crate) struct PublishReceipt {
    pub id: String,
    pub duplicate: bool,
}

/// These values must come from authenticated server context, never JSON params.
#[derive(Clone, Debug)]
pub(crate) struct NoticeProducer {
    pub actor: String,
    pub admin: bool,
}

#[derive(Clone, Copy, Debug, thiserror::Error, PartialEq, Eq)]
pub(crate) enum NoticeError {
    #[error("invalid notification fields, identity, or acknowledgment")]
    Invalid,
    #[error("notification controls require write-capable Code Mode")]
    ReadOnly,
    #[error("notification controls require authenticated actor/client or trusted stdio")]
    Identity,
    #[error("lab:admin scope required to publish agent notifications")]
    Forbidden,
    #[error("notification inbox unavailable or expired")]
    NotFound,
    #[error("dedupe key already belongs to a different notification payload")]
    Conflict,
    #[error("notification capacity reached; retry after acknowledged records expire")]
    Full,
    #[error("notification store busy; retry with the same idempotency key")]
    Busy,
    #[error("durable notification store unavailable; no in-memory fallback")]
    Unavailable,
    #[error(
        "notification deadline exceeded; outcome may be unknown, reconcile with the same IDs before retrying"
    )]
    Deadline,
}

impl NoticeError {
    pub(crate) fn kind(self) -> &'static str {
        match self {
            Self::Invalid => "invalid_param",
            Self::Forbidden | Self::ReadOnly | Self::Identity => "forbidden",
            Self::NotFound => "not_found",
            Self::Conflict => "conflict",
            Self::Full | Self::Busy => "rate_limited",
            Self::Unavailable => "unavailable",
            Self::Deadline => "timeout",
        }
    }
}

impl From<rusqlite::Error> for NoticeError {
    fn from(error: rusqlite::Error) -> Self {
        match error {
            rusqlite::Error::SqliteFailure(code, _)
                if matches!(
                    code.code,
                    rusqlite::ErrorCode::DatabaseBusy | rusqlite::ErrorCode::DatabaseLocked
                ) =>
            {
                Self::Busy
            }
            error => {
                // SQLite messages can include SQL or payloads. Log codes only.
                if let rusqlite::Error::SqliteFailure(code, _) = error {
                    tracing::error!(
                        subsystem = "agent_notifications",
                        operation = "sqlite",
                        sqlite_code = ?code.code,
                        sqlite_extended_code = code.extended_code,
                        "notification storage operation failed"
                    );
                } else {
                    tracing::error!(
                        subsystem = "agent_notifications",
                        operation = "sqlite",
                        "notification storage operation failed without a SQLite status code"
                    );
                }
                Self::Unavailable
            }
        }
    }
}

fn filesystem_failure(operation: &'static str, error: &std::io::Error) -> NoticeError {
    tracing::error!(
        subsystem = "agent_notifications",
        operation,
        io_kind = ?error.kind(),
        os_code = error.raw_os_error(),
        "notification filesystem operation failed"
    );
    NoticeError::Unavailable
}

fn validation_failure(reason: &'static str, observed_value: Option<i64>) -> NoticeError {
    // Schema SQL and integrity diagnostics may contain private names or data.
    tracing::error!(
        subsystem = "agent_notifications",
        operation = "validate_database",
        reason,
        observed_value,
        "notification database validation rejected"
    );
    NoticeError::Unavailable
}

fn validate_integrity(integrity: &str, foreign_violation: bool) -> Result<(), NoticeError> {
    if integrity != "ok" {
        return Err(validation_failure("integrity_check", None));
    }
    if foreign_violation {
        return Err(validation_failure("foreign_keys", None));
    }
    Ok(())
}

#[derive(Clone)]
pub(crate) struct NoticeStore {
    connection: Option<Arc<Mutex<Connection>>>,
    #[cfg(windows)]
    windows_guard: Option<Arc<labby_winjob::fs::SqliteVerificationGuard>>,
    // At most one blocking operation per store can be queued or executing.
    // Callers wait up to `DB_BUDGET` for it asynchronously (see `admission`);
    // the wait occupies no blocking thread. Clones share the permit;
    // separately opened handles to the same file do not.
    permit: Arc<Semaphore>,
    published: Arc<tokio::sync::Notify>,
    /// One wake signal per inbox that has an open push stream, so a publish
    /// wakes only the streams reading the inboxes it wrote to.
    inbox_signals: Arc<Mutex<HashMap<String, Weak<tokio::sync::Notify>>>>,
    installation_root: Option<Arc<Path>>,
}

impl Default for NoticeStore {
    fn default() -> Self {
        Self::disabled()
    }
}

impl NoticeStore {
    #[cfg(test)]
    pub(crate) fn memory() -> Result<Self, NoticeError> {
        Self::from_connection(Connection::open_in_memory()?)
    }

    pub(crate) fn disabled() -> Self {
        Self {
            connection: None,
            #[cfg(windows)]
            windows_guard: None,
            permit: Arc::new(Semaphore::new(1)),
            published: Arc::new(tokio::sync::Notify::new()),
            inbox_signals: Arc::default(),
            installation_root: None,
        }
    }

    fn from_connection(mut connection: Connection) -> Result<Self, NoticeError> {
        // Startup contention has a separate bounded budget from request operations.
        connection.busy_timeout(Duration::from_secs(1))?;
        connection.execute_batch("PRAGMA foreign_keys=ON; PRAGMA synchronous=FULL;")?;
        schema::migrate(&mut connection)?;
        connection.execute_batch("PRAGMA journal_mode=DELETE; PRAGMA max_page_count=4096;")?;
        connection.busy_timeout(Duration::from_millis(25))?;
        Ok(Self {
            connection: Some(Arc::new(Mutex::new(connection))),
            #[cfg(windows)]
            windows_guard: None,
            permit: Arc::new(Semaphore::new(1)),
            published: Arc::new(tokio::sync::Notify::new()),
            inbox_signals: Arc::default(),
            installation_root: None,
        })
    }

    pub(crate) fn bridge_binding(&self, installation: &str) -> Option<String> {
        self.installation_root
            .as_deref()
            .map(|root| inbox_binding(root, installation))
    }

    pub(crate) fn is_enabled(&self) -> bool {
        self.connection.is_some()
    }

    pub(crate) async fn published(&self) {
        self.published.notified().await;
    }

    /// The publish signal for one inbox, so a reader can register interest
    /// before it reads and never miss a publish that lands in between. The
    /// signal lives while a reader holds it.
    pub(crate) fn inbox_signal(&self, inbox: &str) -> Arc<tokio::sync::Notify> {
        let mut signals = self
            .inbox_signals
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(signal) = signals.get(inbox).and_then(Weak::upgrade) {
            return signal;
        }
        signals.retain(|_, signal| signal.strong_count() > 0);
        let signal = Arc::new(tokio::sync::Notify::new());
        signals.insert(inbox.to_owned(), Arc::downgrade(&signal));
        signal
    }

    /// Wake the store-wide waiters and the readers of each inbox written to.
    pub(super) fn notify_published<'a>(&self, inboxes: impl IntoIterator<Item = &'a str>) {
        self.published.notify_waiters();
        let signals = self
            .inbox_signals
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        for inbox in inboxes {
            if let Some(signal) = signals.get(inbox).and_then(Weak::upgrade) {
                signal.notify_waiters();
            }
        }
    }

    /// Open under the validated private installation, before accepting requests.
    pub(crate) async fn open_installation() -> Result<Self, NoticeError> {
        tokio::task::spawn_blocking(|| {
            let paths = crate::installation::InstallationPaths::resolve()
                .map_err(|_| NoticeError::Unavailable)?;
            paths.prepare_root().map_err(|_| NoticeError::Unavailable)?;
            Self::open_at(paths.root())
        })
        .await
        .map_err(|_| NoticeError::Unavailable)?
    }

    pub(crate) fn open_at(root: &Path) -> Result<Self, NoticeError> {
        Self::open_at_attempt(root, false)
    }

    fn open_at_attempt(root: &Path, retried: bool) -> Result<Self, NoticeError> {
        let directory = root.join("agent-notifications");
        crate::installation::secure_file::create_private_dir(&directory)
            .map_err(|error| filesystem_failure("create_directory", &error))?;
        let path = inbox_path(root);
        match std::fs::symlink_metadata(&path) {
            Ok(metadata) => {
                if metadata.len() > 16 * 1024 * 1024
                    || !metadata.is_file()
                    || metadata.file_type().is_symlink()
                {
                    return Err(NoticeError::Unavailable);
                }
                #[cfg(unix)]
                {
                    use std::os::unix::fs::MetadataExt as _;
                    let parent = std::fs::metadata(&directory)
                        .map_err(|error| filesystem_failure("directory_metadata", &error))?;
                    if metadata.mode() & 0o077 != 0
                        || metadata.nlink() != 1
                        || metadata.uid() != parent.uid()
                    {
                        return Err(NoticeError::Unavailable);
                    }
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                match crate::installation::secure_file::publish_new(&path, &[]) {
                    Ok(_) => {}
                    Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                        return if retried {
                            Err(NoticeError::Unavailable)
                        } else {
                            Self::open_at_attempt(root, true)
                        };
                    }
                    Err(error) => return Err(filesystem_failure("create_database", &error)),
                }
            }
            Err(error) => return Err(filesystem_failure("database_metadata", &error)),
        }
        #[cfg(windows)]
        let verified = {
            let guard = labby_winjob::fs::open_sqlite_verification(&path)
                .map_err(|error| filesystem_failure("verify_database", &error))?;
            labby_winjob::fs::verify_private_acl(guard.file())
                .map_err(|error| filesystem_failure("verify_database_acl", &error))?;
            guard
        };
        let flags = rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE
            | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX
            | rusqlite::OpenFlags::SQLITE_OPEN_NOFOLLOW;
        let store = Self {
            installation_root: Some(Arc::from(root)),
            ..Self::from_connection(Connection::open_with_flags(path, flags)?)?
        };
        #[cfg(windows)]
        let store = Self {
            windows_guard: Some(Arc::new(verified)),
            ..store
        };
        Ok(store)
    }

    /// Bounded store operations. A call waits at most `DB_BUDGET` for the
    /// single permit, then gives the admitted work its own `DB_BUDGET`. Keeping
    /// the budgets separate means `Busy` always says nothing committed, while
    /// `Deadline` is reserved for work that started and may still commit.
    ///
    /// Background passes usually hold the permit briefly, so a request that
    /// arrives during one waits instead of failing. It reports `Busy` when the
    /// permit stays held past the admission budget (for example a worker
    /// finishing after its own deadline, or a settled pass on a slow disk) or
    /// when SQLite stays locked past its 25 ms bound.
    pub(super) async fn run<T: Send + 'static>(
        &self,
        work: impl FnOnce(&mut Connection) -> Result<T, NoticeError> + Send + 'static,
    ) -> Result<T, NoticeError> {
        let admitted = self.admission().await?;
        self.run_admitted(admitted, work, Some(DB_BUDGET)).await
    }

    /// Alias of `run` for the Events and joined session presence workers. A
    /// delivery waits for the polling pass that claimed it to release the
    /// connection, rather than reclaim the same row.
    pub(super) async fn run_event<T: Send + 'static>(
        &self,
        work: impl FnOnce(&mut Connection) -> Result<T, NoticeError> + Send + 'static,
    ) -> Result<T, NoticeError> {
        self.run(work).await
    }

    /// The delivery worker owns the result of an admitted claim, offer, or settlement.
    /// Waiting for that result prevents a detached commit from losing its owner.
    /// Admission waits at most `DB_BUDGET`; the work itself has no deadline.
    pub(super) async fn run_event_settled<T: Send + 'static>(
        &self,
        work: impl FnOnce(&mut Connection) -> Result<T, NoticeError> + Send + 'static,
    ) -> Result<T, NoticeError> {
        let admitted = self.admission().await?;
        self.run_admitted(admitted, work, None).await
    }

    /// Wait at most `DB_BUDGET` for the store's single operation permit.
    async fn admission(&self) -> Result<OwnedSemaphorePermit, NoticeError> {
        tokio::time::timeout(DB_BUDGET, Arc::clone(&self.permit).acquire_owned())
            .await
            .map_err(|_| NoticeError::Busy)?
            .map_err(|_| NoticeError::Unavailable)
    }

    async fn run_admitted<T: Send + 'static>(
        &self,
        permit: OwnedSemaphorePermit,
        work: impl FnOnce(&mut Connection) -> Result<T, NoticeError> + Send + 'static,
        deadline: Option<Duration>,
    ) -> Result<T, NoticeError> {
        let db = self.connection.clone().ok_or(NoticeError::Unavailable)?;
        #[cfg(windows)]
        let guard = self.windows_guard.clone();
        // A deadline bounds response latency, not the durable write. The worker
        // retains its permit so a timeout cannot grow an unbounded work queue.
        let worker = tokio::task::spawn_blocking(move || {
            let _permit = permit;
            #[cfg(windows)]
            // Tuple fields drop in order, including on early errors/unwinding.
            let resources = (db, guard);
            #[cfg(windows)]
            let mut connection = resources.0.lock().map_err(|_| NoticeError::Unavailable)?;
            #[cfg(not(windows))]
            let mut connection = db.lock().map_err(|_| NoticeError::Unavailable)?;
            let result = work(&mut connection);
            drop(connection);
            // Close the worker's last connection before releasing Windows pins.
            #[cfg(windows)]
            drop(resources);
            #[cfg(not(windows))]
            drop(db);
            result
        });
        match deadline {
            Some(deadline) => tokio::time::timeout(deadline, worker)
                .await
                .map_err(|_| NoticeError::Deadline)?,
            None => worker.await,
        }
        .map_err(|error| {
            // A panic otherwise reads as a storage outage; name it once here.
            if error.is_panic() {
                tracing::error!(
                    subsystem = "agent_notifications",
                    operation = "store_worker",
                    "notification store operation panicked"
                );
            }
            NoticeError::Unavailable
        })?
    }

    pub(crate) async fn controls(
        &self,
        recipient: NoticeRecipient,
        register: bool,
        ids: Option<Vec<String>>,
    ) -> Result<(Option<InboxAddress>, Option<Vec<String>>), NoticeError> {
        self.controls_for_recipients(recipient, None, register, ids)
            .await
    }

    pub(crate) async fn controls_for_recipients(
        &self,
        recipient: NoticeRecipient,
        alternate: Option<NoticeRecipient>,
        register: bool,
        ids: Option<Vec<String>>,
    ) -> Result<(Option<InboxAddress>, Option<Vec<String>>), NoticeError> {
        if let Some(ids) = &ids {
            validate_acknowledgments(ids)?;
        }
        let key = recipient.key()?;
        let alternate = alternate.as_ref().map(NoticeRecipient::key).transpose()?;
        self.run(move |db| {
            let now = now_ms();
            let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let address = if register {
                Some(register_in(
                    &tx,
                    &key,
                    recipient.scope(),
                    recipient.conversation_owner().as_deref(),
                    now,
                )?)
            } else {
                None
            };
            let acknowledgments = ids
                .as_ref()
                .map(|ids| acknowledge_in(&tx, &key, alternate.as_deref(), ids, now))
                .transpose()?;
            tx.commit()?;
            Ok((address, acknowledgments))
        })
        .await
    }

    #[cfg(test)]
    pub(crate) async fn register(
        &self,
        recipient: NoticeRecipient,
    ) -> Result<InboxAddress, NoticeError> {
        let key = recipient.key()?;
        self.run(move |db| register_at(db, &key, recipient.scope(), now_ms()))
            .await
    }

    pub(crate) async fn publish(
        &self,
        producer: NoticeProducer,
        input: PublishNotice,
    ) -> Result<PublishReceipt, NoticeError> {
        // Authorization before validation or lookup; no recipient enumeration.
        if !producer.admin {
            return Err(NoticeError::Forbidden);
        }
        if !bounded(&producer.actor, 512) {
            return Err(NoticeError::Forbidden);
        }
        validate_publish(&input)?;
        // An alert's source is its event type. Only `publish_alert` may use one.
        if AlertKind::named(&input.source).is_some() {
            return Err(NoticeError::Invalid);
        }
        let publisher = self.clone();
        self.run(move |db| {
            let receipt = publish_at(db, &producer.actor, &input, now_ms())?;
            if !receipt.duplicate {
                publisher.notify_published([input.inbox_id.as_str()]);
            }
            Ok(receipt)
        })
        .await
    }

    /// Publish one alert about Labby itself, with the data its event type
    /// describes. Nobody has to acknowledge alerts, so only the newest few wait
    /// in an inbox and the rest leave room for other notices. All of them stay
    /// readable from a cursor until they expire.
    pub(crate) async fn publish_alert(
        &self,
        input: PublishNotice,
        alert: AlertDetails,
    ) -> Result<PublishReceipt, NoticeError> {
        validate_publish(&input)?;
        if serde_json::to_vec(&alert.data).map_or(true, |data| data.len() > MAX_ALERT_DATA_BYTES) {
            return Err(NoticeError::Invalid);
        }
        let publisher = self.clone();
        self.run(move |db| {
            let receipt = publish_in(db, ALERT_PRODUCER, &input, now_ms(), Some(&alert))?;
            if !receipt.duplicate {
                publisher.notify_published([input.inbox_id.as_str()]);
            }
            Ok(receipt)
        })
        .await
    }

    /// The acceptor builds a candidate envelope. Only commit after it fits; return
    /// that candidate after the durable lease commits, never mutate output early.
    #[cfg(test)]
    pub(crate) async fn deliver<T: Send + 'static>(
        &self,
        recipient: NoticeRecipient,
        accept: impl FnMut(&NoticeBatch) -> Option<T> + Send + 'static,
    ) -> Result<Option<T>, NoticeError> {
        self.deliver_for_recipients(recipient, None, accept).await
    }

    pub(crate) async fn deliver_for_recipients<T: Send + 'static>(
        &self,
        recipient: NoticeRecipient,
        alternate: Option<NoticeRecipient>,
        mut accept: impl FnMut(&NoticeBatch) -> Option<T> + Send + 'static,
    ) -> Result<Option<T>, NoticeError> {
        let key = recipient.key()?;
        let alternate = alternate.as_ref().map(NoticeRecipient::key).transpose()?;
        let offer = move |batch: &NoticeBatch| {
            let accepted = accept(batch)?;
            let ids = batch.notifications.iter().map(|notice| notice.id.clone());
            Some((accepted, ids.collect::<Vec<_>>()))
        };
        let offered = self
            .run(move |db| deliver_at(db, &key, alternate.as_deref(), now_ms(), false, offer))
            .await?;
        let Some((accepted, shown)) = offered else {
            return Ok(None);
        };
        // A step of its own: an offer that came too late to be used stays due.
        // If this fails, an alert is shown again at worst.
        if let Err(error) = self.run(move |db| end_alert_offers(db, &shown)).await {
            tracing::debug!(kind = error.kind(), "shown alerts could not be settled");
        }
        Ok(Some(accepted))
    }

    /// The channel sent NOTICE. If it is an alert, do not offer it again.
    pub(crate) async fn channel_sent(&self, notice: String) -> Result<(), NoticeError> {
        self.run_event_settled(move |db| end_alert_offers(db, &[notice]))
            .await
    }

    /// Wait for an admitted channel offer so a committed lease has a sender.
    /// The channel includes message references only with current session proof.
    pub(crate) async fn deliver_channel<T: Send + 'static>(
        &self,
        recipient: NoticeRecipient,
        include_message_refs: bool,
        accept: impl FnMut(&NoticeBatch) -> Option<T> + Send + 'static,
    ) -> Result<Option<T>, NoticeError> {
        let key = recipient.key()?;
        self.run_event_settled(move |db| {
            deliver_at(db, &key, None, now_ms(), include_message_refs, accept)
        })
        .await
    }

    #[cfg(test)]
    pub(super) async fn await_idle(&self) -> Result<(), NoticeError> {
        let _permit = tokio::time::timeout(Duration::from_secs(3), self.permit.acquire())
            .await
            .map_err(|_| NoticeError::Busy)?
            .map_err(|_| NoticeError::Unavailable)?;
        Ok(())
    }

    /// Avoid refreshing bridge authority during idle channel polls.
    pub(crate) async fn message_reference_due(
        &self,
        recipient: &NoticeRecipient,
    ) -> Result<bool, NoticeError> {
        let key = recipient.key()?;
        self.run(move |db| {
            Ok(db.query_row(
                "SELECT EXISTS(
                   SELECT 1 FROM agent_notices n JOIN agent_inboxes i ON i.id=n.inbox_id
                   WHERE i.recipient=?1 AND i.expires>?2 AND n.expires>?2
                     AND n.next_attempt<=?2 AND n.acknowledged=0 AND n.message_id IS NOT NULL)",
                params![key, now_ms()],
                |row| row.get(0),
            )?)
        })
        .await
    }
}

/// The durable inbox of the installation at `root`.
pub(crate) fn inbox_path(root: &Path) -> std::path::PathBuf {
    root.join("agent-notifications").join("inbox.sqlite3")
}

/// What an alert about Labby itself has beside a notice.
#[derive(Clone, Debug)]
pub(crate) struct AlertDetails {
    pub data: serde_json::Value,
    /// When it happened, in Unix milliseconds. Its lifetime starts then, also
    /// when a reader that comes back gets it later.
    pub at: i64,
    /// Whether Code Mode results and a channel offer it, as they do notices.
    pub offered: bool,
}

/// A location check, not a credential. Salt the canonical root with the
/// installation ID so no path is revealed and copied roots do not match.
pub(crate) fn inbox_binding(root: &Path, installation: &str) -> String {
    let mut digest = Sha256::new();
    digest.update(b"labby-local-notice-store/v1\0");
    digest.update(installation.as_bytes());
    digest.update(b"\0");
    digest.update(root.as_os_str().as_encoded_bytes());
    hex::encode(digest.finalize())
}

pub(crate) fn validate_acknowledgments(ids: &[String]) -> Result<(), NoticeError> {
    if ids.len() > MAX_ACKS || ids.iter().any(|id| !valid_id(id, "notice_")) {
        return Err(NoticeError::Invalid);
    }
    Ok(())
}

fn bounded(value: &str, max: usize) -> bool {
    !value.trim().is_empty() && value.len() <= max && !value.chars().any(char::is_control)
}
fn valid_id(value: &str, prefix: &str) -> bool {
    value
        .strip_prefix(prefix)
        .is_some_and(|id| id.len() == 26 && ulid::Ulid::from_string(id).is_ok())
}
pub(crate) fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |v| i64::try_from(v.as_millis()).unwrap_or(i64::MAX))
}
fn validate_publish(input: &PublishNotice) -> Result<(), NoticeError> {
    validate_publish_reference(input, None)
}

fn validate_publish_reference(
    input: &PublishNotice,
    message_id: Option<&str>,
) -> Result<(), NoticeError> {
    if !valid_id(&input.inbox_id, "inbox_")
        || !bounded(&input.source, 64)
        || !bounded(&input.message, 384)
        || !bounded(&input.dedupe_key, 128)
        || !(1..=86_400).contains(&input.ttl_seconds)
        || message_id.is_some_and(|id| !valid_id(id, "message_"))
    {
        return Err(NoticeError::Invalid);
    }
    let notice = CodeModeNotice {
        id: format!("notice_{}", ulid::Ulid::new()),
        source: input.source.clone(),
        level: input.level,
        message: input.message.clone(),
        message_id: message_id.map(str::to_owned),
        delivery_attempt: u32::MAX,
        expires_at_unix_ms: i64::MAX,
    };
    let batch = NoticeBatch {
        notifications: vec![notice],
        notifications_remaining: MAX_PENDING as usize,
        notifications_are_advisory: true,
    };
    if serde_json::to_vec(&batch).map_or(true, |v| v.len() > MAX_NOTICE_BATCH_BYTES) {
        return Err(NoticeError::Invalid);
    }
    Ok(())
}
pub(super) fn prune(db: &Connection, now: i64) -> Result<(), NoticeError> {
    // Keep live claims counted until the bounded request ends, even if
    // unsubscribe or expiry has already made their data ineligible.
    db.execute(
        "DELETE FROM agent_event_subscriptions WHERE (expires <= ?1 OR active=0)
         AND NOT EXISTS (SELECT 1 FROM agent_event_deliveries WHERE subscription_id=agent_event_subscriptions.id AND claim_until>?1)",
        [now],
    )?;
    db.execute(
        "UPDATE agent_event_subscriptions SET previous_secret=NULL,previous_until=0
         WHERE previous_until>0 AND previous_until<=?1",
        [now],
    )?;
    db.execute(
        "DELETE FROM agent_notices WHERE expires<=?1
         AND NOT EXISTS (SELECT 1 FROM agent_event_deliveries WHERE notice_id=agent_notices.id AND claim_until>?1)",
        [now],
    )?;
    // An expired receipt can release its retry key even while a leased
    // notice pins the body. Expiry governs reads, independently of GC.
    db.execute(
        "UPDATE agent_messages SET idempotency_key=NULL
         WHERE expires<=?1 AND idempotency_key IS NOT NULL",
        [now],
    )?;
    db.execute(
        "DELETE FROM agent_messages WHERE expires<=?1 AND NOT EXISTS
         (SELECT 1 FROM agent_notices WHERE message_id=agent_messages.id)",
        [now],
    )?;
    db.execute(
        "DELETE FROM agent_message_sessions WHERE retained_until<=?1",
        [now],
    )?;
    db.execute(
        "DELETE FROM agent_inboxes WHERE expires<=?1
         AND NOT EXISTS (SELECT 1 FROM agent_notices WHERE inbox_id=agent_inboxes.id)
         AND NOT EXISTS (SELECT 1 FROM agent_event_subscriptions WHERE inbox_id=agent_inboxes.id)
         AND NOT EXISTS (SELECT 1 FROM agent_message_sessions WHERE inbox_id=agent_inboxes.id)",
        [now],
    )?;
    Ok(())
}
#[cfg(test)]
fn register_at(
    db: &mut Connection,
    key: &str,
    scope: &str,
    now: i64,
) -> Result<InboxAddress, NoticeError> {
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let address = register_in(&tx, key, scope, None, now)?;
    tx.commit()?;
    Ok(address)
}
pub(super) fn register_in(
    tx: &Connection,
    key: &str,
    scope: &str,
    owner: Option<&str>,
    now: i64,
) -> Result<InboxAddress, NoticeError> {
    prune(tx, now)?;
    let existing: Option<(String, i64)> = tx
        .query_row(
            "SELECT id,expires FROM agent_inboxes WHERE recipient=?",
            [key],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let id = if let Some((id, expires)) = existing {
        if expires <= now {
            // An expired inbox can still hold a network lease. Keep the old
            // address expired until the worker releases that lease.
            return Err(NoticeError::Busy);
        }
        id
    } else {
        let (count, owned): (i64, i64) = tx.query_row(
            "SELECT count(*), count(CASE WHEN conversation_owner=? THEN 1 END) FROM agent_inboxes",
            [owner],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        if count >= MAX_INBOXES || owned >= MAX_CONVERSATION_INBOXES_PER_ACTOR {
            return Err(NoticeError::Full);
        }
        format!("inbox_{}", ulid::Ulid::new())
    };
    let ttl = if scope == MESSAGE_INBOX_SCOPE {
        MESSAGE_RETENTION_MS
    } else {
        INBOX_TTL_MS
    };
    let expires = now.saturating_add(ttl);
    tx.execute(
        "INSERT INTO agent_inboxes(id,recipient,scope,expires,conversation_owner) VALUES(?,?,?,?,?)
        ON CONFLICT(recipient) DO UPDATE SET expires=excluded.expires, conversation_owner=coalesce(agent_inboxes.conversation_owner,excluded.conversation_owner)",
        params![id, key, scope, expires, owner],
    )?;
    Ok(InboxAddress {
        id,
        scope: scope.to_owned(),
        expires_at_unix_ms: expires,
        delivery: "at_least_once_until_ack_or_expiry",
    })
}
fn publish_at(
    db: &mut Connection,
    actor: &str,
    input: &PublishNotice,
    now: i64,
) -> Result<PublishReceipt, NoticeError> {
    publish_in(db, actor, input, now, None)
}

fn publish_in(
    db: &mut Connection,
    actor: &str,
    input: &PublishNotice,
    now: i64,
    alert: Option<&AlertDetails>,
) -> Result<PublishReceipt, NoticeError> {
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    prune(&tx, now)?;
    notice_inbox_expiry(&tx, input, now, false)?;
    let payload = notice_payload(input, alert)?;
    let prior: Option<(String, String)> = tx
        .query_row(
            "SELECT id,payload FROM agent_notices WHERE inbox_id=? AND producer=? AND dedupe_key=?",
            params![input.inbox_id, actor, input.dedupe_key],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    if let Some((id, prior)) = prior {
        if prior != payload {
            return Err(NoticeError::Conflict);
        }
        tx.commit()?;
        return Ok(PublishReceipt {
            id,
            duplicate: true,
        });
    }
    let mut admission = if alert.is_some() {
        admit_alert(&tx, &input.inbox_id, now)?
    } else {
        admit_notice_targets(&tx, std::slice::from_ref(&input.inbox_id))?
    };
    let receipt = insert_notice_in(&tx, &mut admission, actor, input, now, None, alert)?;
    tx.commit()?;
    tracing::debug!(
        subsystem = "agent_notifications",
        action = "publish",
        duplicate = false,
        "agent notice persisted"
    );
    Ok(receipt)
}

fn notice_inbox_expiry(
    tx: &Connection,
    input: &PublishNotice,
    now: i64,
    message_reference: bool,
) -> Result<i64, NoticeError> {
    tx.query_row(
        "SELECT expires FROM agent_inboxes WHERE id=?1 AND expires>?2
         AND (scope<>?3 OR ?4)",
        params![input.inbox_id, now, MESSAGE_INBOX_SCOPE, message_reference],
        |r| r.get(0),
    )
    .optional()?
    .ok_or(NoticeError::NotFound)
}

fn notice_payload(
    input: &PublishNotice,
    alert: Option<&AlertDetails>,
) -> Result<String, NoticeError> {
    let (source, message) = (input.source.as_str(), input.message.as_str());
    match alert {
        None => serde_json::to_string(&(source, input.level, message, input.ttl_seconds)),
        Some(alert) => {
            serde_json::to_string(&(source, input.level, message, input.ttl_seconds, &alert.data))
        }
    }
    .map_err(|_| NoticeError::Invalid)
}

/// Make room for one more alert in this inbox: acknowledge all but the newest
/// few that still wait, and end the oldest that can be replayed.
fn admit_alert(tx: &Connection, inbox: &str, now: i64) -> Result<NoticeAdmission, NoticeError> {
    let kept: i64 = tx.query_row(
        "SELECT count(*) FROM agent_notices WHERE producer=?",
        [ALERT_PRODUCER],
        |row| row.get(0),
    )?;
    if kept >= MAX_ALERTS {
        return Err(NoticeError::Full);
    }
    let older = tx
        .prepare(
            "SELECT id FROM agent_notices
             WHERE inbox_id=?1 AND producer=?2 AND acknowledged=0
             ORDER BY seq DESC LIMIT -1 OFFSET ?3",
        )?
        .query_map(
            params![inbox, ALERT_PRODUCER, MAX_PENDING_ALERTS - 1],
            |row| row.get::<_, String>(0),
        )?
        .collect::<Result<Vec<_>, _>>()?;
    for id in older {
        tx.execute("UPDATE agent_notices SET acknowledged=1 WHERE id=?", [&id])?;
        stop_notice_delivery_in(tx, &id)?;
    }
    // Expiry, unlike deletion, waits for a webhook request that is under way.
    tx.execute(
        "UPDATE agent_notices SET expires=?3 WHERE id IN
            (SELECT id FROM agent_notices WHERE inbox_id=?1 AND producer=?2 AND expires>?3
             ORDER BY seq DESC LIMIT -1 OFFSET ?4)",
        params![inbox, ALERT_PRODUCER, now, MAX_ALERTS_PER_RECIPIENT - 1],
    )?;
    Ok(NoticeAdmission(BTreeSet::from([inbox.to_owned()])))
}

/// Single-use admission for each target within the caller's write transaction.
pub(super) struct NoticeAdmission(BTreeSet<String>);

pub(super) fn admit_notice_targets(
    tx: &Connection,
    inboxes: &[String],
) -> Result<NoticeAdmission, NoticeError> {
    let ids: BTreeSet<_> = inboxes.iter().cloned().collect();
    if ids.len() != inboxes.len() {
        return Err(NoticeError::Invalid);
    }
    let counts = |r: &rusqlite::Row<'_>| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?));
    let (kept, pending) = tx.query_row(
        "SELECT count(*),count(*) FILTER (WHERE acknowledged=0) FROM agent_notices
         WHERE producer<>?",
        [ALERT_PRODUCER],
        counts,
    )?;
    let added = ids.len() as i64;
    if pending.saturating_add(added) > MAX_PENDING || kept.saturating_add(added) > MAX_KEPT {
        return Err(NoticeError::Full);
    }
    let mut owned = tx.prepare(
        "SELECT count(*),count(*) FILTER (WHERE acknowledged=0) FROM agent_notices
         WHERE inbox_id=? AND producer<>?",
    )?;
    for inbox in &ids {
        let (kept, pending) = owned.query_row([inbox.as_str(), ALERT_PRODUCER], counts)?;
        if pending >= MAX_PER_RECIPIENT || kept >= MAX_KEPT_PER_RECIPIENT {
            return Err(NoticeError::Full);
        }
    }
    Ok(NoticeAdmission(ids))
}

pub(super) fn insert_notice_in(
    tx: &Connection,
    admission: &mut NoticeAdmission,
    actor: &str,
    input: &PublishNotice,
    now: i64,
    message_id: Option<&str>,
    alert: Option<&AlertDetails>,
) -> Result<PublishReceipt, NoticeError> {
    if !admission.0.remove(&input.inbox_id) {
        return Err(NoticeError::Invalid);
    }
    validate_publish_reference(input, message_id)?;
    let inbox_expires = notice_inbox_expiry(tx, input, now, message_id.is_some())?;
    let id = format!("notice_{}", ulid::Ulid::new());
    let created = alert.map_or(now, |alert| alert.at);
    let next_attempt = if alert.is_none_or(|alert| alert.offered) {
        0
    } else {
        NEVER
    };
    let expires = created
        .saturating_add(i64::from(input.ttl_seconds) * 1_000)
        .min(inbox_expires);
    let level = match input.level {
        NoticeLevel::Info => "info",
        NoticeLevel::Warning => "warning",
    };
    // Allocate the replay sequence in the same transaction as the insert, so a
    // rolled-back publish never leaves a gap in the inbox's event log.
    let seq: i64 = tx
        .query_row(
            "UPDATE agent_inboxes SET last_seq=last_seq+1 WHERE id=? RETURNING last_seq",
            [&input.inbox_id],
            |row| row.get(0),
        )
        .map_err(|error| notice_write_error(error, message_id.is_some()))?;
    tx.execute(
        "INSERT INTO agent_notices
            (id,inbox_id,producer,dedupe_key,payload,source,level,message,created,expires,message_id,seq,next_attempt)
         VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?)",
        params![id, input.inbox_id, actor, input.dedupe_key, notice_payload(input, alert)?, input.source,
            level, input.message, created, expires, message_id, seq, next_attempt],
    )
    .map_err(|error| notice_write_error(error, message_id.is_some()))?;
    super::agent_events::enqueue(tx, &id, input, now, expires, message_id, seq, alert)?;
    Ok(PublishReceipt {
        id,
        duplicate: false,
    })
}

/// An atomic message write that hits the private page budget is a capacity
/// failure. Keep existing notice and startup diagnostics and error semantics.
pub(super) fn notice_write_error(error: rusqlite::Error, session_message: bool) -> NoticeError {
    let full = session_message
        && matches!(
            &error,
            rusqlite::Error::SqliteFailure(code, _) if code.code == rusqlite::ErrorCode::DiskFull
        );
    let original = NoticeError::from(error);
    if full { NoticeError::Full } else { original }
}
#[cfg(test)]
fn acknowledge_at(
    db: &mut Connection,
    key: &str,
    ids: &[String],
    now: i64,
) -> Result<Vec<String>, NoticeError> {
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let acknowledged = acknowledge_in(&tx, key, None, ids, now)?;
    tx.commit()?;
    Ok(acknowledged)
}
fn acknowledge_in(
    tx: &Connection,
    key: &str,
    alternate: Option<&str>,
    ids: &[String],
    now: i64,
) -> Result<Vec<String>, NoticeError> {
    let mut acknowledged = Vec::new();
    for id in ids {
        // Never reveal whether an unknown/foreign ID exists, and never ACK a notice
        // that this recipient has not been offered. Repeated own ACKs are idempotent.
        if tx.execute(
            "UPDATE agent_notices SET acknowledged=1 WHERE id=?1 AND (attempts>0 OR webhook_offered=1) AND expires>?2
            AND message_id IS NULL
            AND inbox_id IN (SELECT id FROM agent_inboxes WHERE recipient IN (?3,?4) AND expires>?2)",
            params![id, now, key, alternate],
        )? > 0
            && !acknowledged.contains(id)
        {
            stop_notice_delivery_in(tx, id)?;
            acknowledged.push(id.clone());
        }
    }
    Ok(acknowledged)
}

pub(super) fn stop_notice_delivery_in(tx: &Connection, id: &str) -> Result<(), NoticeError> {
    // Stop retries, but keep a current claim counted until its worker releases
    // it or it expires. An ACK cannot recall a request already on the wire.
    tx.execute(
        "UPDATE agent_event_deliveries SET status='stopped' WHERE notice_id=? AND status='pending'",
        [id],
    )?;
    Ok(())
}

/// An alert is news, not a task: once shown, it is not offered again, whether
/// it is acknowledged or not. Other notices keep their retries.
fn end_alert_offers(db: &Connection, shown: &[String]) -> Result<(), NoticeError> {
    for id in shown {
        db.execute(
            "UPDATE agent_notices SET next_attempt=?1 WHERE id=?2 AND producer=?3",
            params![NEVER, id, ALERT_PRODUCER],
        )?;
    }
    Ok(())
}

fn deliver_at<T>(
    db: &mut Connection,
    key: &str,
    alternate: Option<&str>,
    now: i64,
    include_message_refs: bool,
    mut accept: impl FnMut(&NoticeBatch) -> Option<T>,
) -> Result<Option<T>, NoticeError> {
    let exists = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM agent_inboxes WHERE recipient IN (?1,?2) AND expires>?3)",
        params![key, alternate, now],
        |r| r.get::<_, bool>(0),
    )?;
    if !exists {
        return Ok(None);
    }
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let total: i64 = tx.query_row(
        "SELECT count(*) FROM agent_notices WHERE acknowledged=0 AND expires>?3 AND next_attempt<?5
         AND (?4 OR message_id IS NULL)
         AND inbox_id IN (SELECT id FROM agent_inboxes WHERE recipient IN (?1,?2) AND expires>?3)",
        params![key, alternate, now, include_message_refs, NEVER],
        |r| r.get(0),
    )?;
    let notices = {
        let mut query = tx.prepare(
            "SELECT id,source,level,message,attempts,expires,message_id FROM agent_notices
            WHERE acknowledged=0 AND expires>?3 AND next_attempt<=?3
            AND (?4 OR message_id IS NULL)
            AND inbox_id IN (SELECT id FROM agent_inboxes WHERE recipient IN (?1,?2) AND expires>?3)
            ORDER BY next_attempt,created,id LIMIT 3",
        )?;
        query
            .query_map(params![key, alternate, now, include_message_refs], |r| {
                let level: String = r.get(2)?;
                Ok(CodeModeNotice {
                    id: r.get(0)?,
                    source: r.get(1)?,
                    level: if level == "warning" {
                        NoticeLevel::Warning
                    } else {
                        NoticeLevel::Info
                    },
                    message: r.get(3)?,
                    message_id: r.get(6)?,
                    delivery_attempt: r.get::<_, u32>(4)?.saturating_add(1),
                    expires_at_unix_ms: r.get(5)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?
    };
    for count in (1..=notices.len().min(MAX_BATCH)).rev() {
        let batch = NoticeBatch {
            notifications: notices[..count].to_vec(),
            notifications_remaining: total as usize - count,
            notifications_are_advisory: true,
        };
        if serde_json::to_vec(&batch).map_or(true, |v| v.len() > MAX_NOTICE_BATCH_BYTES) {
            continue;
        }
        let Some(value) = accept(&batch) else {
            continue;
        };
        for notice in &batch.notifications {
            let delay = (30_000_i64 * (1_i64 << notice.delivery_attempt.saturating_sub(1).min(4)))
                .min(300_000);
            tx.execute(
                "UPDATE agent_notices SET attempts=?,next_attempt=? WHERE id=?",
                params![
                    notice.delivery_attempt,
                    now.saturating_add(delay),
                    notice.id
                ],
            )?;
        }
        tx.commit()?;
        tracing::debug!(
            subsystem = "agent_notifications",
            action = "offer",
            count,
            "agent notice delivery lease committed"
        );
        return Ok(Some(value));
    }
    Ok(None)
}

/// A temporary installation root with no symlink anywhere in its path.
///
/// The store opens SQLite with `SQLITE_OPEN_NOFOLLOW`, which refuses a path
/// that has a symlink in any component. Production roots are canonical, since
/// the installation resolver canonicalizes them, but on macOS the system
/// temporary directory sits behind the `/var -> private/var` symlink. A plain
/// `tempfile::tempdir()` root there makes every open fail with `Unavailable`.
#[cfg(test)]
pub(crate) fn test_root() -> tempfile::TempDir {
    let parent = std::env::temp_dir()
        .canonicalize()
        .expect("canonical system temporary directory");
    tempfile::tempdir_in(parent).expect("temporary installation root")
}

/// Backoff between attempts of one contended store call: about 1.4 s in total.
/// `tests/agent_session_messaging.rs` keeps a twin `RETRY_BACKOFF_MS`, because
/// an integration test crate cannot see `cfg(test)` items.
#[cfg(test)]
pub(crate) const CONTENDED_BACKOFF_MS: [u64; 6] = [30, 60, 120, 240, 480, 500];

/// Retry a store call the way the documented contention contract tells every
/// caller to: `Busy` and `Deadline` are retryable outcomes, so repeat the same
/// arguments (same dedupe key or ACK IDs) with backoff.
///
/// Tests that drive a separate store handle, standing in for another process
/// on the same file, use this: contention on a slow disk is expected behavior,
/// not a test failure. The store's own fail-fast limits stay unchanged.
#[cfg(test)]
pub(crate) async fn retry_contended<T, Fut>(
    mut operation: impl FnMut() -> Fut,
) -> Result<T, NoticeError>
where
    Fut: Future<Output = Result<T, NoticeError>>,
{
    for delay in CONTENDED_BACKOFF_MS {
        match operation().await {
            Err(error @ (NoticeError::Busy | NoticeError::Deadline)) => {
                eprintln!("store call returned {error:?}, retrying the same arguments");
                tokio::time::sleep(Duration::from_millis(delay)).await;
            }
            outcome => return outcome,
        }
    }
    operation().await
}

#[cfg(test)]
mod tests;

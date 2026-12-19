//! Shared vocabulary and the seams between the host's parts.
//!
//! The host core consumes [`SessionStore`] and [`ProviderRuntime`]; the store
//! implements the first, the provider runtime the second, and the provider
//! runtime consumes the [`AccountLaunch`] that an [`AccountResolver`] returns.
//! Raw ACP payloads cross these seams as JSON so that nothing an adapter sends
//! is lost before the mapper decides what it becomes.

use std::collections::BTreeMap;
use std::fmt;
use std::future::Future;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::Result;

macro_rules! string_id {
    ($(#[$meta:meta])* $name:ident) => {
        $(#[$meta])*
        #[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
        #[serde(transparent)]
        pub struct $name(String);

        impl $name {
            /// Wrap an existing identifier.
            #[must_use]
            pub fn new(value: impl Into<String>) -> Self {
                Self(value.into())
            }

            /// The identifier as text.
            #[must_use]
            pub fn as_str(&self) -> &str {
                &self.0
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(&self.0)
            }
        }
    };
}

string_id!(
    /// A host session, the AHP session URI's identity. Not the adapter's own id.
    SessionId
);
string_id!(
    /// One stored Claude or Codex login.
    AccountId
);
string_id!(
    /// The Labby principal that owns a session or account, as the product's
    /// access store names it. Opaque to this crate.
    OwnerId
);

impl SessionId {
    /// A fresh random session id.
    #[must_use]
    pub fn generate() -> Self {
        Self(uuid::Uuid::new_v4().to_string())
    }
}

/// Which agent an adapter runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ProviderKind {
    /// Claude Code through `claude-agent-acp`.
    Claude,
    /// Codex through `codex-acp`.
    Codex,
}

impl ProviderKind {
    /// Stable lowercase name, as AHP's `provider` field carries it.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Claude => "claude",
            Self::Codex => "codex",
        }
    }
}

/// Position of an action in one session's log. Starts at 1; 0 means "before
/// the first action", so replay from `Seq(0)` returns everything.
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(transparent)]
pub struct Seq(pub u64);

impl Seq {
    /// The sequence number after this one.
    #[must_use]
    pub const fn next(self) -> Self {
        Self(self.0 + 1)
    }
}

/// Lifecycle of a host session.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionStatus {
    /// The adapter is starting or resuming.
    Starting,
    /// Ready for a prompt.
    Idle,
    /// A turn is running.
    Running,
    /// Closed by a client or the owner.
    Closed,
    /// The adapter failed or the host stopped mid-turn; resumable.
    Failed,
}

/// Durable description of one session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionRecord {
    /// Host session id.
    pub id: SessionId,
    /// Owning principal.
    pub owner: OwnerId,
    /// Which agent runs it.
    pub provider: ProviderKind,
    /// Account the session runs under; kept for resume.
    pub account: Option<AccountId>,
    /// The adapter's own session id, once the adapter has answered.
    pub provider_session_id: Option<String>,
    /// Working directories; the first is the adapter's `cwd`.
    pub working_directories: Vec<PathBuf>,
    /// Title, from the agent or a client.
    pub title: Option<String>,
    /// Current lifecycle state.
    pub status: SessionStatus,
    /// Last sequence number written for this session.
    pub last_seq: Seq,
    /// Creation time.
    pub created_at: jiff::Timestamp,
    /// Last change.
    pub updated_at: jiff::Timestamp,
}

/// One AHP action in a session's log, stored and replayed verbatim.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ActionRecord {
    /// Session the action belongs to.
    pub session_id: SessionId,
    /// Position in that session's log.
    pub seq: Seq,
    /// When the host accepted or produced it.
    pub recorded_at: jiff::Timestamp,
    /// The AHP action as JSON.
    pub action: Value,
}

/// A secret string whose `Debug` output is redacted. Never log or persist
/// [`SecretValue::expose`]'s result.
#[derive(Clone, PartialEq, Eq, Deserialize)]
#[serde(transparent)]
pub struct SecretValue(String);

impl SecretValue {
    /// Wrap a secret.
    #[must_use]
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }

    /// The secret itself, for handing to a child process or a header.
    #[must_use]
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for SecretValue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("SecretValue(<redacted>)")
    }
}

/// What an account adds to an adapter's launch: its id and the environment
/// that selects it (`CLAUDE_CODE_OAUTH_TOKEN` for Claude, `CODEX_HOME` for
/// Codex). Held in memory only.
#[derive(Debug, Clone)]
pub struct AccountLaunch {
    /// The account chosen, after defaults are applied.
    pub account_id: AccountId,
    /// Environment variables set on the adapter process.
    pub env: BTreeMap<String, SecretValue>,
}

/// An MCP server passed to the agent in ACP `session/new`.
#[derive(Debug, Clone)]
pub struct McpEndpoint {
    /// Server name the agent sees.
    pub name: String,
    /// Streamable HTTP URL.
    pub url: String,
    /// Session-scoped bearer token.
    pub bearer: SecretValue,
}

/// Everything the provider runtime needs to start or resume one session.
#[derive(Debug, Clone)]
pub struct StartSession {
    /// Host session id.
    pub session_id: SessionId,
    /// Owning principal.
    pub owner: OwnerId,
    /// Which agent to run.
    pub provider: ProviderKind,
    /// Account environment for the adapter process.
    pub account: AccountLaunch,
    /// Adapter working directory.
    pub cwd: PathBuf,
    /// MCP servers for `session/new`.
    pub mcp_servers: Vec<McpEndpoint>,
    /// Adapter session id to resume instead of creating a new one.
    pub resume: Option<String>,
}

/// The adapter's answer to a start or resume.
#[derive(Debug, Clone)]
pub struct StartedSession {
    /// The adapter's own session id.
    pub provider_session_id: String,
    /// The adapter's `session/new` or `session/resume` result, verbatim
    /// (modes, models, config options).
    pub result: Value,
}

/// Something an adapter sent the host, kept as raw ACP JSON-RPC parts.
#[derive(Debug, Clone, PartialEq)]
pub enum ProviderEvent {
    /// An ACP notification such as `session/update`, or an extension method.
    Notification {
        /// Host session it belongs to.
        session_id: SessionId,
        /// ACP method name.
        method: String,
        /// Params, verbatim.
        params: Value,
    },
    /// An agent-to-client request such as `session/request_permission` or an
    /// elicitation. Answer it with [`ProviderRuntime::respond`].
    Request {
        /// Host session it belongs to.
        session_id: SessionId,
        /// JSON-RPC id to answer with.
        request_id: Value,
        /// ACP method name.
        method: String,
        /// Params, verbatim.
        params: Value,
    },
    /// The adapter process for this session ended.
    Exited {
        /// Host session it belonged to.
        session_id: SessionId,
        /// Exit status or reason, for display.
        reason: String,
    },
}

/// Where the provider runtime sends [`ProviderEvent`]s. Bounded, so a slow
/// host applies backpressure instead of dropping events.
pub type ProviderEventSink = tokio::sync::mpsc::Sender<ProviderEvent>;

/// Drives ACP adapters. Implemented by the provider runtime; the host and
/// mapper call it. Requests and notifications are raw ACP so that the mapper
/// owns every translation.
pub trait ProviderRuntime: Send + Sync {
    /// Start or resume a session, spawning or reusing the account's adapter.
    fn start(&self, request: StartSession) -> impl Future<Output = Result<StartedSession>> + Send;

    /// Send an ACP request for a session (for example `session/prompt` or
    /// `session/set_mode`) and return its result.
    fn request(
        &self,
        session_id: &SessionId,
        method: &str,
        params: Value,
    ) -> impl Future<Output = Result<Value>> + Send;

    /// Send an ACP notification for a session (for example `session/cancel`).
    fn notify(
        &self,
        session_id: &SessionId,
        method: &str,
        params: Value,
    ) -> impl Future<Output = Result<()>> + Send;

    /// Answer an agent-to-client request from a [`ProviderEvent::Request`]:
    /// `Ok` carries the JSON-RPC result, `Err` the JSON-RPC error object.
    fn respond(
        &self,
        session_id: &SessionId,
        request_id: Value,
        outcome: std::result::Result<Value, Value>,
    ) -> impl Future<Output = Result<()>> + Send;

    /// Stop a session; the adapter exits when it has no sessions left.
    fn close(&self, session_id: &SessionId) -> impl Future<Output = Result<()>> + Send;
}

/// Persists sessions and their action logs. Implemented by the store; the
/// host calls it.
pub trait SessionStore: Send + Sync {
    /// Insert or replace a session record.
    fn put_session(&self, record: &SessionRecord) -> impl Future<Output = Result<()>> + Send;

    /// Read one session.
    fn get_session(
        &self,
        session_id: &SessionId,
    ) -> impl Future<Output = Result<Option<SessionRecord>>> + Send;

    /// List an owner's sessions, newest first.
    fn list_sessions(
        &self,
        owner: &OwnerId,
    ) -> impl Future<Output = Result<Vec<SessionRecord>>> + Send;

    /// Append actions in one transaction and advance the session's
    /// `last_seq`. Fails with `Conflict` if a sequence number is not the next.
    fn append_actions(&self, actions: &[ActionRecord]) -> impl Future<Output = Result<()>> + Send;

    /// Actions with `seq` greater than `after`, oldest first, at most `limit`.
    fn actions_after(
        &self,
        session_id: &SessionId,
        after: Seq,
        limit: usize,
    ) -> impl Future<Output = Result<Vec<ActionRecord>>> + Send;
}

/// Chooses the account a session runs under. Implemented by accounts; the
/// host calls it before [`ProviderRuntime::start`].
pub trait AccountResolver: Send + Sync {
    /// The launch environment for `requested`, or for the owner's default
    /// account for `provider` when `requested` is `None`.
    fn resolve(
        &self,
        owner: &OwnerId,
        provider: ProviderKind,
        requested: Option<&AccountId>,
    ) -> impl Future<Output = Result<AccountLaunch>> + Send;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn provider_kind_uses_ahp_names() {
        assert_eq!(serde_json::to_value(ProviderKind::Codex).unwrap(), "codex");
        let parsed: ProviderKind = serde_json::from_value("claude".into()).unwrap();
        assert_eq!(parsed, ProviderKind::Claude);
        assert_eq!(parsed.as_str(), "claude");
    }

    #[test]
    fn ids_serialize_as_plain_strings() {
        let id = SessionId::new("abc");
        assert_eq!(serde_json::to_value(&id).unwrap(), "abc");
        assert_ne!(SessionId::generate(), SessionId::generate());
    }

    #[test]
    fn secret_debug_is_redacted() {
        let secret = SecretValue::new("sk-test-not-real");
        assert!(!format!("{secret:?}").contains("sk-test"));
        assert_eq!(secret.expose(), "sk-test-not-real");
    }

    #[test]
    fn seq_starts_before_first_action() {
        assert_eq!(Seq::default().next(), Seq(1));
    }
}

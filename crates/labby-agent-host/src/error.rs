//! Stable agent-host errors.

use thiserror::Error;

/// Agent host result.
pub type Result<T> = std::result::Result<T, AgentHostError>;

/// Failures preserved until a product surface maps them.
#[derive(Debug, Error)]
pub enum AgentHostError {
    /// Input failed protocol or parameter validation.
    #[error("invalid agent host request: {0}")]
    InvalidRequest(String),
    /// A session, account or record does not exist.
    #[error("agent host record not found: {0}")]
    NotFound(String),
    /// The caller may not act on this session or account.
    #[error("not allowed to act on this agent session or account")]
    Forbidden,
    /// The request conflicts with current state, such as a turn already running.
    #[error("agent host state conflict: {0}")]
    Conflict(String),
    /// A process that the host did not start has the agent session open.
    #[error(
        "this chat is open in another Claude Code, for example in a terminal; close it there and try again, or go on with the chat there"
    )]
    HeldElsewhere,
    /// Something the host needs does not work now, here or on another Labby.
    /// The message says what, why and what to do.
    #[error("{0}")]
    Unavailable(String),
    /// The adapter answered with an error or broke the protocol.
    #[error("agent provider failed: {0}")]
    Provider(String),
    /// The adapter process exited.
    #[error("agent provider process exited: {0}")]
    ProviderExited(String),
    /// Spawning or talking to a process or file failed.
    #[error("agent host I/O failed: {0}")]
    Io(#[from] std::io::Error),
    /// SQLite persistence failed.
    #[error("agent host persistence failed: {0}")]
    Store(#[from] rusqlite::Error),
    /// JSON encoding or decoding failed.
    #[error("agent host JSON failed: {0}")]
    Json(#[from] serde_json::Error),
}

impl AgentHostError {
    /// Stable kind for surface mapping and agent-facing errors.
    #[must_use]
    pub const fn kind(&self) -> &'static str {
        match self {
            Self::InvalidRequest(_) | Self::Json(_) => "invalid_param",
            Self::NotFound(_) => "not_found",
            Self::Forbidden => "forbidden",
            Self::Conflict(_) | Self::HeldElsewhere => "conflict",
            Self::Unavailable(_) => "service_unavailable",
            Self::Provider(_) => "upstream_error",
            Self::ProviderExited(_) => "not_connected",
            Self::Io(_) | Self::Store(_) => "internal_error",
        }
    }
}

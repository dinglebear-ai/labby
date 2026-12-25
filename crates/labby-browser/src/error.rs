//! Stable browser-bridge errors.

use thiserror::Error;

/// Browser bridge result.
pub type Result<T> = std::result::Result<T, BrowserError>;

/// Failure that the paired extension reported for one dispatched page call.
///
/// The reported kind is peer input, so only this fixed vocabulary crosses into
/// Labby's error contract, and each entry carries Labby's own message. The
/// extension reports most of these without proving that the page tool never
/// ran, so no message says that nothing happened in the page.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PageToolFailure {
    /// The page tool threw, or the extension reported an unrecognized failure.
    Failed,
    /// Browser access is paused or the site is no longer granted.
    PermissionDenied,
    /// The page's live tool catalog differs from the reviewed one.
    StaleCatalog,
    /// The page no longer offers the named tool.
    ToolNotFound,
    /// The page has no usable WebMCP interface.
    WebMcpUnavailable,
    /// The page tool returned more than the bridge may carry.
    ResultTooLarge,
    /// The page's bounded cancellation record is full.
    CapacityExhausted,
    /// The page's renderer process ended during the call.
    RendererCrashed,
    /// The extension's service worker ended during the call.
    WorkerCrashed,
}

impl PageToolFailure {
    /// Stable agent-facing error kind.
    #[must_use]
    pub const fn kind(self) -> &'static str {
        match self {
            Self::Failed => "tool_failed",
            Self::PermissionDenied => "permission_denied",
            Self::StaleCatalog => "stale_catalog",
            Self::ToolNotFound => "tool_not_found",
            Self::WebMcpUnavailable => "webmcp_unavailable",
            Self::ResultTooLarge => "result_too_large",
            Self::CapacityExhausted => "browser_call_capacity_exhausted",
            Self::RendererCrashed => "renderer_crashed",
            Self::WorkerCrashed => "worker_crashed",
        }
    }

    const fn message(self) -> &'static str {
        match self {
            Self::Failed => {
                "the page tool reported a failure; it may already have changed the page or its site"
            }
            Self::PermissionDenied => {
                "browser access is paused or not granted for this site; the operator can restore it in the Labby extension"
            }
            Self::StaleCatalog => "the page's tools changed since this catalog was reviewed",
            Self::ToolNotFound => "the page reported that it does not offer this tool",
            Self::WebMcpUnavailable => "the page does not offer a usable WebMCP interface",
            Self::ResultTooLarge => {
                "the page tool's result exceeds the browser bridge limit; the tool itself may have completed"
            }
            Self::CapacityExhausted => {
                "the page's call record is full; reload the page before invoking another tool"
            }
            Self::RendererCrashed => "the page crashed during the tool call",
            Self::WorkerCrashed => "the browser extension stopped during the tool call",
        }
    }
}

/// Failures preserved until a product surface maps them.
#[derive(Debug, Error)]
pub enum BrowserError {
    /// Input failed protocol validation.
    #[error("invalid browser request: {0}")]
    InvalidRequest(String),
    /// A requested durable record does not exist.
    #[error("browser bridge record not found")]
    NotFound,
    /// Authentication or signature verification failed.
    #[error("browser authentication failed")]
    AuthenticationFailed,
    /// A browser is not currently connected.
    #[error("the selected browser is not connected")]
    BrowserOffline,
    /// The bounded pending-call capacity has been exhausted.
    #[error("too many browser tool calls are pending")]
    ServerBusy,
    /// A page call exceeded its deadline.
    #[error("the page tool exceeded its time limit")]
    ToolTimeout,
    /// The caller cancelled the page call.
    #[error("the page tool call was cancelled")]
    Cancelled,
    /// The browser document or catalog revision changed.
    #[error("the browser document changed before the tool call completed")]
    StaleDocument,
    /// The extension reported that the page call failed.
    #[error("{}", .0.message())]
    PageTool(PageToolFailure),
    /// Protected browser storage could not be opened or owned.
    #[error("browser storage protection failed: {0}")]
    StorageIo(#[from] std::io::Error),
    /// SQLite persistence failed.
    #[error("browser bridge persistence failed: {0}")]
    Store(#[from] rusqlite::Error),
    /// JSON encoding or decoding failed.
    #[error("browser protocol JSON failed: {0}")]
    Json(#[from] serde_json::Error),
    /// Internal connection routing ended unexpectedly.
    #[error("browser connection ended unexpectedly")]
    ConnectionClosed,
}

impl BrowserError {
    /// Classify a failure kind reported by the paired extension.
    pub(crate) fn from_page_tool(kind: &str) -> Self {
        Self::PageTool(match kind {
            "stale_document" => return Self::StaleDocument,
            "AbortError" => return Self::Cancelled,
            "permission_denied" => PageToolFailure::PermissionDenied,
            "stale_catalog" => PageToolFailure::StaleCatalog,
            "tool_not_found" => PageToolFailure::ToolNotFound,
            "webmcp_unavailable" => PageToolFailure::WebMcpUnavailable,
            "result_too_large" => PageToolFailure::ResultTooLarge,
            "browser_call_capacity_exhausted" => PageToolFailure::CapacityExhausted,
            "renderer_crashed" => PageToolFailure::RendererCrashed,
            "worker_crashed" => PageToolFailure::WorkerCrashed,
            _ => PageToolFailure::Failed,
        })
    }

    /// Stable agent-facing error kind.
    #[must_use]
    pub const fn kind(&self) -> &'static str {
        match self {
            Self::InvalidRequest(_) => "invalid_request",
            Self::NotFound => "not_found",
            Self::AuthenticationFailed => "auth_failed",
            Self::BrowserOffline | Self::ConnectionClosed => "browser_offline",
            Self::ServerBusy => "server_busy",
            Self::ToolTimeout => "tool_timeout",
            Self::Cancelled => "cancelled",
            Self::StaleDocument => "stale_document",
            Self::PageTool(failure) => failure.kind(),
            Self::StorageIo(_) | Self::Store(_) | Self::Json(_) => "internal_error",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::BrowserError;

    #[test]
    fn closed_transport_is_offline_but_persistence_failure_remains_internal() {
        assert_eq!(BrowserError::ConnectionClosed.kind(), "browser_offline");
        assert_eq!(
            BrowserError::Store(rusqlite::Error::InvalidQuery).kind(),
            "internal_error"
        );
    }
}

//! Helper constructors for [`ToolError`] envelopes. Dispatchers should
//! prefer these over building variants inline — keeps envelope shape
//! consistent across services.
#![allow(dead_code)]

use crate::dispatch::error::ToolError;

/// Build an `unknown_action` envelope with a list of valid actions.
#[must_use]
pub fn unknown_action(service: &str, action: &str, valid: Vec<String>) -> ToolError {
    ToolError::UnknownAction {
        message: format!("unknown action `{action}` for service `{service}`"),
        valid,
        hint: None,
    }
}

/// Build a `missing_param` envelope.
#[must_use]
pub fn missing_param(param: &str) -> ToolError {
    ToolError::MissingParam {
        message: format!("missing required parameter `{param}`"),
        param: param.to_string(),
    }
}

/// Build an `invalid_param` envelope.
#[must_use]
pub fn invalid_param(param: &str, reason: &str) -> ToolError {
    ToolError::InvalidParam {
        message: format!("invalid parameter `{param}`: {reason}"),
        param: param.to_string(),
    }
}

/// Build an `unknown_instance` envelope listing valid labels.
#[must_use]
pub fn unknown_instance(label: &str, valid: Vec<String>) -> ToolError {
    ToolError::UnknownInstance {
        message: format!("unknown instance `{label}`"),
        valid,
    }
}

// ── DispatchError ─────────────────────────────────────────────────────────────

/// A structured MCP dispatch error with a stable `kind` tag.
///
/// Implements [`std::error::Error`] so it survives the `anyhow::Error` chain
/// and can be recovered via `anyhow::Error::downcast_ref` in `serve.rs`.
#[derive(Debug, Clone)]
pub struct DispatchError {
    /// Stable kind tag. Carries the kind the dispatcher declared verbatim so
    /// this seam never rewrites a caller-visible error contract; static kinds
    /// stay borrowed.
    pub kind: std::borrow::Cow<'static, str>,
    /// Human-readable message.
    pub message: String,
    /// Optional list of valid values (for `unknown_action`, `unknown_instance`).
    pub valid: Option<Vec<String>>,
    /// Optional parameter name (for `missing_param`, `invalid_param`).
    pub param: Option<String>,
    /// Optional fuzzy hint.
    pub hint: Option<String>,
}

impl std::fmt::Display for DispatchError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.kind, self.message)
    }
}

impl std::error::Error for DispatchError {}

impl DispatchError {
    /// Unknown action — includes list of valid actions.
    #[must_use]
    pub fn unknown_action(service: &str, action: &str, valid: Vec<String>) -> Self {
        Self {
            kind: std::borrow::Cow::Borrowed("unknown_action"),
            message: format!("unknown action `{action}` for service `{service}`"),
            valid: Some(valid),
            param: None,
            hint: None,
        }
    }

    /// Required parameter missing.
    #[must_use]
    pub fn missing_param(param: &'static str) -> Self {
        Self {
            kind: std::borrow::Cow::Borrowed("missing_param"),
            message: format!("missing required parameter `{param}`"),
            valid: None,
            param: Some(param.to_string()),
            hint: None,
        }
    }

    /// Parameter present but wrong type or value.
    #[must_use]
    pub fn invalid_param(param: &'static str, reason: &str) -> Self {
        Self {
            kind: std::borrow::Cow::Borrowed("invalid_param"),
            message: format!("invalid parameter `{param}`: {reason}"),
            valid: None,
            param: Some(param.to_string()),
            hint: None,
        }
    }

    /// Unknown multi-instance label.
    #[must_use]
    pub fn unknown_instance(label: &str, valid: Vec<String>) -> Self {
        Self {
            kind: std::borrow::Cow::Borrowed("unknown_instance"),
            message: format!("unknown instance `{label}`"),
            valid: Some(valid),
            param: None,
            hint: None,
        }
    }

    /// Wrap an SDK/transport error preserving its kind tag.
    #[must_use]
    pub fn sdk(kind: &'static str, message: impl std::fmt::Display) -> Self {
        Self {
            kind: std::borrow::Cow::Borrowed(kind),
            message: message.to_string(),
            valid: None,
            param: None,
            hint: None,
        }
    }
}

// `From<DispatchError> for anyhow::Error` is covered by anyhow's blanket
// `impl<E: StdError + Send + Sync + 'static> From<E> for anyhow::Error`.
// An explicit impl here would conflict — no explicit impl needed.

// ── From<ToolError> for DispatchError ────────────────────────────────────────
//
// Converts a `ToolError` to `DispatchError` without string round-tripping
// through `Display`. This keeps `extract_error_info` on path 1 (downcast)
// instead of path 2 (JSON re-parse), preserving all structured fields.

impl From<ToolError> for DispatchError {
    fn from(te: ToolError) -> Self {
        match te {
            ToolError::UnknownAction {
                message,
                valid,
                hint,
            } => Self {
                kind: std::borrow::Cow::Borrowed("unknown_action"),
                message,
                valid: Some(valid),
                param: None,
                hint,
            },
            ToolError::MissingParam { message, param } => Self {
                kind: std::borrow::Cow::Borrowed("missing_param"),
                message,
                valid: None,
                param: Some(param),
                hint: None,
            },
            ToolError::InvalidParam { message, param } => Self {
                kind: std::borrow::Cow::Borrowed("invalid_param"),
                message,
                valid: None,
                param: Some(param),
                hint: None,
            },
            ToolError::UnknownInstance { message, valid } => Self {
                kind: std::borrow::Cow::Borrowed("unknown_instance"),
                message,
                valid: Some(valid),
                param: None,
                hint: None,
            },
            ToolError::ConfirmationRequired { message } => Self {
                kind: std::borrow::Cow::Borrowed("confirmation_required"),
                message,
                valid: None,
                param: None,
                hint: None,
            },
            ToolError::Conflict { message, .. } => Self {
                kind: std::borrow::Cow::Borrowed("conflict"),
                message,
                valid: None,
                param: None,
                hint: None,
            },
            ToolError::Forbidden { message, .. } => Self {
                kind: std::borrow::Cow::Borrowed("forbidden"),
                message,
                valid: None,
                param: None,
                hint: None,
            },
            ToolError::AmbiguousTool { message, valid } => Self {
                kind: std::borrow::Cow::Borrowed("ambiguous_tool"),
                message,
                valid: Some(valid),
                param: None,
                hint: None,
            },
            // The declared kind crosses this seam verbatim. Collapsing an
            // unlisted kind here would rewrite the agent-facing contract and
            // turn a typed outage into an unexplained internal error.
            ToolError::Sdk { sdk_kind, message } => Self {
                kind: std::borrow::Cow::Owned(sdk_kind),
                message,
                valid: None,
                param: None,
                hint: None,
            },
            // DispatchError is the anyhow-survivable serve-boundary shape; it
            // has no channel for the refined contract payload, so only the
            // canonical kind + message cross this seam.
            ToolError::Contract { kind, payload } => Self {
                kind: std::borrow::Cow::Owned(kind),
                message: payload.message,
                valid: None,
                param: None,
                hint: None,
            },
        }
    }
}

pub(crate) fn canonical_kind(s: &str) -> &'static str {
    match s {
        "unknown_action" => "unknown_action",
        "unknown_subaction" => "unknown_subaction",
        "missing_param" => "missing_param",
        "invalid_param" => "invalid_param",
        "unknown_instance" => "unknown_instance",
        "unknown_execution" => "unknown_execution",
        "unknown_service" => "unknown_service",
        "confirmation_required" => "confirmation_required",
        "interceptor_refused" => "interceptor_refused",
        "interceptor_failed" => "interceptor_failed",
        "conflict" => "conflict",
        "auth_failed" => "auth_failed",
        "not_found" => "not_found",
        "rate_limited" => "rate_limited",
        "validation_failed" => "validation_failed",
        "network_error" => "network_error",
        "server_error" => "server_error",
        "decode_error" => "decode_error",
        "internal_error" => "internal_error",
        "upstream_error" => "upstream_error",
        "tool_error" => "tool_error",
        "http_only" => "http_only",
        "route_scope_denied" => "route_scope_denied",
        "restart_required" => "restart_required",
        "stale_suggestion" => "stale_suggestion",
        // Preserve the browser bridge's typed failures across the anyhow
        // dispatch boundary so callers can recover without guessing messages.
        "invalid_request" => "invalid_request",
        "browser_offline" => "browser_offline",
        "server_busy" => "server_busy",
        "tool_timeout" => "tool_timeout",
        "cancelled" => "cancelled",
        "stale_document" => "stale_document",
        "tool_failed" => "tool_failed",
        "permission_denied" => "permission_denied",
        "stale_catalog" => "stale_catalog",
        "tool_not_found" => "tool_not_found",
        "webmcp_unavailable" => "webmcp_unavailable",
        "result_too_large" => "result_too_large",
        "browser_call_capacity_exhausted" => "browser_call_capacity_exhausted",
        "renderer_crashed" => "renderer_crashed",
        "worker_crashed" => "worker_crashed",
        _ => "internal_error",
    }
}

#[cfg(test)]
mod tests {
    use super::canonical_kind;
    use crate::dispatch::error::ToolError;

    #[test]
    fn browser_error_kinds_survive_the_mcp_dispatch_boundary() {
        use labby_browser::{BrowserError, PageToolFailure};
        let errors = [
            BrowserError::InvalidRequest("bad document".into()),
            BrowserError::NotFound,
            BrowserError::AuthenticationFailed,
            BrowserError::BrowserOffline,
            BrowserError::ConnectionClosed,
            BrowserError::ServerBusy,
            BrowserError::ToolTimeout,
            BrowserError::Cancelled,
            BrowserError::StaleDocument,
            BrowserError::StorageIo(std::io::Error::other("storage unavailable")),
            BrowserError::PageTool(PageToolFailure::Failed),
            BrowserError::PageTool(PageToolFailure::PermissionDenied),
            BrowserError::PageTool(PageToolFailure::StaleCatalog),
            BrowserError::PageTool(PageToolFailure::ToolNotFound),
            BrowserError::PageTool(PageToolFailure::WebMcpUnavailable),
            BrowserError::PageTool(PageToolFailure::ResultTooLarge),
            BrowserError::PageTool(PageToolFailure::CapacityExhausted),
            BrowserError::PageTool(PageToolFailure::RendererCrashed),
            BrowserError::PageTool(PageToolFailure::WorkerCrashed),
        ];
        for error in errors {
            let expected = error.kind();
            let dispatch = super::DispatchError::from(ToolError::Sdk {
                sdk_kind: expected.into(),
                message: error.to_string(),
            });
            let erased = anyhow::Error::new(dispatch);
            assert_eq!(
                erased.downcast_ref::<super::DispatchError>().unwrap().kind,
                expected,
                "browser error must retain its recovery contract"
            );
            assert_eq!(canonical_kind(expected), expected);
        }
        assert_eq!(canonical_kind("unrecognized_peer_kind"), "internal_error");
    }

    #[test]
    fn canonical_kind_round_trips_all_tool_error_kinds() {
        let variants = [
            ToolError::UnknownAction {
                message: String::new(),
                valid: vec![],
                hint: None,
            },
            ToolError::MissingParam {
                message: String::new(),
                param: "p".into(),
            },
            ToolError::InvalidParam {
                message: String::new(),
                param: "p".into(),
            },
            ToolError::UnknownInstance {
                message: String::new(),
                valid: vec![],
            },
            ToolError::ConfirmationRequired {
                message: String::new(),
            },
            ToolError::Sdk {
                sdk_kind: "auth_failed".into(),
                message: String::new(),
            },
            ToolError::Sdk {
                sdk_kind: "internal_error".into(),
                message: String::new(),
            },
            ToolError::Sdk {
                sdk_kind: "upstream_error".into(),
                message: String::new(),
            },
            ToolError::Sdk {
                sdk_kind: "tool_error".into(),
                message: String::new(),
            },
            ToolError::Sdk {
                sdk_kind: "http_only".into(),
                message: String::new(),
            },
            ToolError::Sdk {
                sdk_kind: "route_scope_denied".into(),
                message: String::new(),
            },
            ToolError::Sdk {
                sdk_kind: "restart_required".into(),
                message: String::new(),
            },
        ];

        for err in variants {
            let kind = err.kind();
            assert_eq!(
                canonical_kind(kind),
                kind,
                "canonical_kind({kind:?}) should round-trip"
            );
        }
    }
}

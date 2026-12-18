//! Typed failure of a routed upstream task request (`tasks/get`,
//! `tasks/update`, `tasks/cancel`).
//!
//! Labby's own routing failures (unknown or foreign handle, store outage,
//! deadline, cancellation) stay gateway errors. A JSON-RPC error the upstream
//! returned is kept verbatim so the MCP proxy can hand it to the client with
//! the same code, message and data.

use super::CapabilityCallError;

/// Why a routed task request failed.
#[derive(Debug, Clone, PartialEq)]
pub enum TaskRouteError {
    /// A gateway-side failure, reported with Labby's own task error contract.
    Gateway(String),
    /// The upstream answered with a JSON-RPC error. `message` is the bounded
    /// text used by logs and the historical string surfaces.
    Upstream {
        data: Box<rmcp::ErrorData>,
        message: String,
    },
}

impl TaskRouteError {
    /// Classify a failed upstream task RPC.
    pub(super) fn from_capability(error: CapabilityCallError) -> Self {
        match error {
            // `-32022` concerns the version Labby negotiated with the
            // upstream, not the client's session with Labby, so it stays a
            // gateway error (same choice as `tools/call`).
            CapabilityCallError::Mcp { data, message }
                if !crate::upstream::tool_error::is_labby_originated_error(&data)
                    && data.code != rmcp::model::ErrorCode::UNSUPPORTED_PROTOCOL_VERSION =>
            {
                Self::Upstream { data, message }
            }
            other => Self::Gateway(other.to_string()),
        }
    }

    /// The historical string form of this failure.
    #[must_use]
    pub fn into_message(self) -> String {
        match self {
            Self::Gateway(message) | Self::Upstream { message, .. } => message,
        }
    }
}

impl From<String> for TaskRouteError {
    fn from(message: String) -> Self {
        Self::Gateway(message)
    }
}

/// The JSON-RPC error a task request returns to the client: the upstream's
/// own error unchanged, or Labby's task error contract for its own failures.
#[must_use]
pub fn task_route_protocol_error(error: TaskRouteError) -> rmcp::ErrorData {
    match error {
        TaskRouteError::Upstream { data, .. } => *data,
        TaskRouteError::Gateway(message) => super::task_protocol_error(message),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn upstream_task_errors_pass_through_and_gateway_errors_keep_labby_contract() {
        let upstream = rmcp::ErrorData::new(
            rmcp::model::ErrorCode(-32_042),
            "open the consent page",
            Some(
                serde_json::json!({"elicitations": [{"url": "https://idp.example/consent?state=abc"}]}),
            ),
        );
        let error = TaskRouteError::from_capability(CapabilityCallError::Mcp {
            data: Box::new(upstream.clone()),
            message: "upstream `alpha` tasks/get failed".to_string(),
        });
        assert_eq!(task_route_protocol_error(error.clone()), upstream);
        assert_eq!(error.into_message(), "upstream `alpha` tasks/get failed");

        let missing = task_route_protocol_error(TaskRouteError::from("task not found".to_string()));
        assert_eq!(missing.code, rmcp::model::ErrorCode::INVALID_PARAMS);
        let timeout = task_route_protocol_error(TaskRouteError::from_capability(
            CapabilityCallError::Timeout {
                message: "tasks/get timed out".to_string(),
            },
        ));
        assert_eq!(timeout.code, rmcp::model::ErrorCode::INTERNAL_ERROR);
        assert_eq!(timeout.message, "tasks/get timed out");
    }
}

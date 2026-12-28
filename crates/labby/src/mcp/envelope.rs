//! Structured JSON envelopes returned by every MCP tool dispatch.
//! Shape is identical to what the API emits (see `api/error.rs`)
//! so clients can share error-handling logic across transports.

use serde::{Deserialize, Serialize};

// ToolError is surface-neutral and lives in dispatch/error.rs.
// Re-exported here so existing `use crate::mcp::envelope::ToolError` paths keep working.
pub use crate::dispatch::error::ToolError;

/// Successful tool result wrapper.
#[allow(dead_code)]
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct ToolEnvelope<T> {
    /// The tool's result payload.
    pub data: T,
}

impl<T> ToolEnvelope<T> {
    /// Wrap a value in an envelope.
    pub const fn new(data: T) -> Self {
        Self { data }
    }
}

// ── Spec-conformant envelope builders ────────────────────────────────────────
//
// `serve.rs` uses these to produce the wire shape required by the MCP spec:
//   success: `{ ok: true,  service, action, data }`
//   error:   `{ ok: false, service, action, error: { kind, message, … } }`

use labby_runtime::agent_error::{AgentErrorContext, build_agent_error_value};
use serde_json::{Value, json};

/// Build a success envelope.
///
/// ```json
/// { "ok": true, "service": "gateway-alpha", "action": "status.list", "data": […] }
/// ```
///
/// This shape is advertised as every builtin tool's MCP `outputSchema`
/// (`mcp/permanent_tools.rs::dispatch_envelope_output_schema`, published at
/// docs/contracts/schemas/dispatch-envelope.schema.json, contract at
/// docs/contracts/mcp-tool-output.md). Adding or renaming a field here
/// REQUIRES updating that schema in the same commit.
#[must_use]
pub fn build_success(service: &str, action: &str, data: Value) -> Value {
    let mut envelope = json!({
        "ok": true,
        "service": service,
        "action": action,
    });
    envelope["data"] = data;
    envelope
}

/// Build an error envelope.
///
/// ```json
/// { "ok": false, "service": "gateway-alpha", "action": "status.update",
///   "error": { "kind": "missing_param", "message": "…" } }
/// ```
#[must_use]
pub fn build_error(service: &str, action: &str, kind: &str, message: &str) -> Value {
    let context = AgentErrorContext::for_service_action(service, action);
    json!({
        "ok": false,
        "service": service,
        "action": action,
        "error": build_agent_error_value(kind, message, None, &context),
    })
}

/// Build an error envelope with extra structured fields (e.g. `valid`, `param`).
#[must_use]
pub fn build_error_extra(
    service: &str,
    action: &str,
    kind: &str,
    message: &str,
    extra: &Value,
) -> Value {
    let context = AgentErrorContext::for_service_action(service, action);
    build_error_with_context(service, action, kind, message, Some(extra), &context)
}

/// Build an error envelope with a fully-populated [`AgentErrorContext`].
///
/// Use this when the caller already holds REFINED `origin`/`recovery`/
/// `side_effects` metadata (e.g. from a `CodeModeCallError`): context values
/// win over the kind-derived recomputation inside `build_agent_error_value`,
/// so the refinement is preserved instead of clobbered.
#[must_use]
pub fn build_error_with_context(
    service: &str,
    action: &str,
    kind: &str,
    message: &str,
    extra: Option<&Value>,
    context: &AgentErrorContext,
) -> Value {
    json!({
        "ok": false,
        "service": service,
        "action": action,
        "error": build_agent_error_value(kind, message, extra, context),
    })
}

#[cfg(test)]
mod tests;

//! Retained host trace admission, including rejected and artifact call rows.

use super::*;
use std::collections::{HashMap, HashSet};
use std::ops::Deref;

pub(crate) const MAX_HOST_TRACE_ROWS: usize = 4096;
pub(super) const MAX_HOST_TRACE_BYTES: usize = 4 * 1024 * 1024;

#[derive(Default)]
pub(super) struct HostTrace {
    calls: Vec<(u64, CodeModeExecutedCall)>,
    bytes: usize,
    reservations: HashMap<u64, (usize, CodeModeExecutedCall)>,
    reserved_bytes: usize,
    /// Failed calls that may have changed something, whatever their kind says.
    had_effects: HashSet<u64>,
}

impl Deref for HostTrace {
    type Target = [(u64, CodeModeExecutedCall)];

    fn deref(&self) -> &Self::Target {
        &self.calls
    }
}

impl HostTrace {
    /// Reserve a row and its minimum encoded bytes before dispatch/publication.
    /// Optional completion metadata can still exhaust the byte budget later;
    /// that fails explicitly with possible prior side effects and a partial trace.
    pub(super) fn reserve(&mut self, seq: u64, id: &str) -> Result<(), ToolError> {
        if self.reservations.contains_key(&seq) || self.calls.iter().any(|(seen, _)| *seen == seq) {
            return Err(ToolError::Sdk {
                sdk_kind: "internal_error".into(),
                message: "Code Mode runner reused a traced protocol sequence".into(),
            });
        }
        if self.calls.len() + self.reservations.len() >= MAX_HOST_TRACE_ROWS {
            return Err(trace_budget_error());
        }
        let minimum = CodeModeExecutedCall {
            upstream_content: None,
            id: id.into(),
            ok: false,
            elapsed_ms: 0,
            start_ms: None,
            params: None,
            params_digest: None,
            error_kind: Some("outcome_unknown".into()),
            ui: None,
        };
        let bytes = encoded_bytes(&minimum, self.remaining_bytes())?;
        self.reservations.insert(seq, (bytes, minimum));
        self.reserved_bytes += bytes;
        Ok(())
    }

    /// The script settled while these calls were outstanding. Their effects
    /// may already have occurred, so retain each reserved row as unresolved.
    pub(super) fn finish_outstanding(&mut self) {
        self.calls
            .extend(self.reservations.drain().map(|(seq, (_, row))| (seq, row)));
        self.bytes += self.reserved_bytes;
        self.reserved_bytes = 0;
    }

    pub(super) fn try_push(&mut self, call: (u64, CodeModeExecutedCall)) -> Result<(), ToolError> {
        let reserved = self
            .reservations
            .remove(&call.0)
            .map_or(0, |(bytes, _)| bytes);
        self.reserved_bytes -= reserved;
        if self.calls.len() + self.reservations.len() >= MAX_HOST_TRACE_ROWS {
            return Err(trace_budget_error());
        }
        let bytes = encoded_bytes(&call.1, self.remaining_bytes()).map_err(|error| {
            if error.kind() != "trace_budget_exceeded" {
                return error;
            }
            let mut error = CodeModeCallError::from(error).with_tool(call.1.id.clone());
            // Retain bounded completed-outcome provenance without the oversized
            // params/UI metadata that exhausted the trace. Prior work can have
            // effects even though this row could not be retained.
            error.evidence = Some(crate::CodeModeErrorEvidence {
                structured_content: Some(json!({"trace_event": {
                    "seq": call.0, "id": call.1.id, "ok": call.1.ok,
                    "elapsed_ms": call.1.elapsed_ms,
                    "error_kind": call.1.error_kind.as_deref().map(|kind| labby_runtime::redact::sanitize_error_text(kind, 128)),
                    "row_retained": false,
                }})),
                ..crate::CodeModeErrorEvidence::default()
            });
            error.into_contract_tool_error()
        })?;
        self.bytes += bytes;
        self.calls.push(call);
        Ok(())
    }

    /// Keep what the error of call `seq` says about effects: its row holds only
    /// the kind, which the server may have picked.
    pub(super) fn note_failure(&mut self, seq: u64, error: &CodeModeCallError) {
        if error.side_effects != crate::CodeModeSideEffectRisk::NoneExpected {
            self.had_effects.insert(seq);
        }
    }

    /// Whether a call of this run may have changed something before `failure`
    /// ended it. Calls that are still outstanding count.
    pub(super) fn may_have_had_effects(
        &self,
        failure: &CodeModeCallError,
        is_read_only: impl Fn(&str) -> bool,
    ) -> bool {
        self.calls
            .iter()
            .map(|(seq, call)| (seq, call))
            .chain(self.reservations.iter().map(|(seq, (_, call))| (seq, call)))
            .any(|(seq, call)| {
                let kind = call.error_kind.as_deref();
                let is_failure = kind == Some(failure.kind())
                    && failure.tool.as_deref() == Some(call.id.as_str());
                let ran = self.had_effects.contains(seq)
                    || kind.is_none_or(|kind| {
                        labby_runtime::agent_error::side_effects_for_kind(kind)
                            != crate::CodeModeSideEffectRisk::NoneExpected
                    });
                ran && !is_failure && !is_read_only(&call.id)
            })
    }

    fn remaining_bytes(&self) -> usize {
        // Include brackets and commas for the prospective calls[] array, not
        // just row payloads. Pending reservations already consume row capacity.
        let array_overhead = 2 + self.calls.len() + self.reservations.len();
        MAX_HOST_TRACE_BYTES.saturating_sub(self.bytes + self.reserved_bytes + array_overhead)
    }
}

fn trace_budget_error() -> ToolError {
    let mut error = CodeModeCallError::new(
        "trace_budget_exceeded",
        format!(
            "Code Mode host trace exceeds {MAX_HOST_TRACE_ROWS} rows or {MAX_HOST_TRACE_BYTES} serialized row bytes"
        ),
    );
    error.side_effects = crate::CodeModeSideEffectRisk::Possible;
    error.recovery.guidance = "Execution stopped at the host trace limit. Earlier tool calls or artifact writes may have completed; inspect the partial trace and effects before reducing or repeating the work.".into();
    error.into_contract_tool_error()
}

/// Count serialized row bytes without allocating another complete JSON buffer.
fn encoded_bytes(call: &CodeModeExecutedCall, limit: usize) -> Result<usize, ToolError> {
    crate::protocol::serialized_len_within(call, limit).map_err(|error| match error {
        crate::protocol::SerializedLenError::Exceeded => trace_budget_error(),
        crate::protocol::SerializedLenError::Encode => ToolError::Sdk {
            sdk_kind: "internal_error".into(),
            message: "failed to encode a Code Mode trace row".into(),
        },
    })
}

#[cfg(test)]
#[path = "host_trace_tests.rs"]
mod tests;

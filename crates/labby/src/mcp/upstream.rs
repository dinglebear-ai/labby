//! Upstream-proxy result normalization shared by direct MCP tool calls.

use labby_gateway::upstream::pool::CapabilityCallError;
use labby_gateway::upstream::tool_error::{
    McpToolSafetyHints, enrich_completed_tool_error_result, is_labby_originated_error,
};
use rmcp::ErrorData;
use rmcp::model::{CallToolResult, ErrorCode};

/// Fully-qualified `<upstream>::<tool>` identity for envelopes and messages.
/// Shared by the upstream proxy tail (`call_tool_upstream.rs`) and result
/// normalization below.
pub(crate) fn qualified_upstream_tool(upstream: &str, service: &str) -> String {
    if service.contains("::") {
        service.to_string()
    } else {
        format!("{upstream}::{service}")
    }
}

/// The upstream's own JSON-RPC error carried by a failed proxied request, to
/// return to the client unchanged (same code, message and data).
///
/// Shared by every proxied method — `tools/call`, `resources/read`,
/// `prompts/get`, `completion/complete` and Tasks — on the pooled, relay and
/// subject-scoped paths. `None` means the failure is Labby's own and keeps
/// Labby's envelope:
///
/// - any failure that is not an upstream JSON-RPC error (routing, upstream
///   unreachable, timeout, queue/size limits, cancellation, OAuth reauth);
/// - an exposure denial the pool produced itself and marked as
///   Labby-originated;
/// - `-32022` (unsupported protocol version): the upstream rejected the
///   version Labby negotiated with it, which says nothing about the client's
///   own session with Labby. Passing it on would ask the client to
///   renegotiate a session that works.
pub(crate) fn upstream_rpc_error(error: &CapabilityCallError) -> Option<ErrorData> {
    match error {
        CapabilityCallError::Mcp { data, .. }
            if !is_labby_originated_error(data)
                && data.code != ErrorCode::UNSUPPORTED_PROTOCOL_VERSION =>
        {
            Some(data.as_ref().clone())
        }
        _ => None,
    }
}

/// Normalize a completed upstream `CallToolResult` for the model.
///
/// Success and `isError: true` results alike keep the upstream's `content`,
/// `structuredContent` and `_meta` unchanged; an error result only gains
/// Labby's own `_meta["ai.dinglebear.labby/error"]` contract.
///
/// A completed MCP result — even with `isError: true` — proves the upstream
/// protocol connection worked. Tool-local failures are model-visible but never
/// breaker/health failures, so this function deliberately returns no
/// "counts as failure" signal: the proxy must not record health state for
/// completed results (the pool already recorded success in
/// `timed_capability_call` / `call_tool_relayed`).
pub(crate) fn normalize_upstream_result(
    service: &str,
    action: &str,
    upstream: &str,
    result: CallToolResult,
    safety: &McpToolSafetyHints,
) -> (CallToolResult, &'static str) {
    if result.is_error != Some(true) {
        return (result, "ok");
    }

    let tool = qualified_upstream_tool(upstream, service);
    enrich_completed_tool_error_result(service, action, &tool, Some(upstream), result, safety)
}

#[cfg(test)]
mod tests;

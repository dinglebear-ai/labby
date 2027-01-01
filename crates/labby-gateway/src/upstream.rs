//! Upstream MCP server proxy — shared types and connection pool.
//!
//! This is the runtime home of `UpstreamPool`. It is re-exported from Labby's
//! `crate::dispatch::upstream` compatibility shim so every existing surface
//! (CLI, MCP, HTTP API) keeps the same import path. The pool is surface-neutral:
//! both the MCP and API surfaces need access to it, and the layer contract
//! forbids `api -> mcp` dependencies, so it cannot live under either surface.
//
// Some public gateway primitives are exercised only by specific surfaces or tests.
// Keep the scoped dead-code allows on those modules rather than inventing product
// dependencies solely to satisfy the compiler.
pub mod agent_host_peer;
#[allow(dead_code)]
pub mod auth;
pub mod direct_stdio;
#[allow(dead_code)]
pub mod http_client;
#[allow(dead_code)]
pub mod pool;
#[allow(dead_code)]
pub mod process_guard;
mod sse_fields;
pub use crate::security::spawn_guard;
pub mod tool_error;
#[allow(dead_code)]
pub mod transport;
#[allow(dead_code)]
pub mod types;

/// Tools with this descriptor marker require the client's direct transport.
pub const TRANSPORT_LOCAL_TOOL_META: &str = "ai.dinglebear.labby/transportLocal";

#[must_use]
pub fn is_transport_local_tool(tool: &rmcp::model::Tool) -> bool {
    tool.meta
        .as_ref()
        .and_then(|meta| meta.get(TRANSPORT_LOCAL_TOOL_META))
        .and_then(serde_json::Value::as_bool)
        == Some(true)
}

#[cfg(test)]
pub(crate) mod test_isolation;

//! MCP transport layer — the translation between Labby operations and
//! the Model Context Protocol. See `crates/labby/src/mcp/CLAUDE.md` for
//! the full rulebook on dispatch, envelopes, and the shared catalog.

/// The largest request that Labby's MCP endpoints take. It holds a whole file of
/// [`crate::dispatch::file_stash::MAX_INLINE_FILE_BYTES`] as base64, and is as
/// much as MCP clients take in an answer.
pub(crate) const MAX_REQUEST_BYTES: usize = 16 * 1024 * 1024;

/// The path segment, under each MCP address, that serves files-extension
/// relay transfers (`files_relay`).
pub(crate) const FILES_RELAY_SEGMENT: &str = "labby-files";

#[cfg(feature = "gateway")]
pub(crate) mod a2ui_extension;
pub(crate) mod agent_error;
#[cfg(feature = "gateway")]
mod agent_events;
#[cfg(feature = "gateway")]
mod approval_page;
#[cfg(feature = "gateway")]
pub(crate) mod bound_access;
#[cfg(feature = "gateway")]
pub mod bridge;
pub(crate) mod cache_hints;
pub mod call_tool;
#[cfg(feature = "gateway")]
pub mod call_tool_codemode;
#[cfg(feature = "gateway")]
pub mod call_tool_upstream;
pub mod catalog;
pub(crate) mod catalog_churn;
pub(crate) mod catalog_coalesce;
pub(crate) mod catalog_notifications;
#[cfg(feature = "gateway")]
pub(crate) mod channel_alerts;
#[cfg(feature = "gateway")]
pub(crate) mod claude_channel;
pub(crate) mod client_bridge;
#[cfg(feature = "gateway")]
pub(crate) mod codemode_input;
#[cfg(feature = "gateway")]
pub(crate) mod codemode_input_inline;
#[cfg(feature = "gateway")]
pub(crate) mod codemode_native;
#[cfg(feature = "gateway")]
pub(crate) mod codemode_progress;
#[cfg(feature = "gateway")]
pub(crate) mod codemode_record;
pub mod completion;
pub mod context;
pub mod envelope;
pub mod error;
#[cfg(feature = "gateway")]
pub(crate) mod extension_notices;
#[cfg(feature = "gateway")]
pub(crate) mod extension_proxy;
pub(crate) mod extensions;
pub(crate) mod file_stash;
#[cfg(feature = "gateway")]
pub(crate) mod files_extension;
#[cfg(feature = "gateway")]
pub(crate) mod files_relay;
pub mod handlers_prompts;
pub mod handlers_resources;
pub mod handlers_tools;
#[cfg(feature = "gateway")]
pub mod in_process_peer;
mod instructions;
#[cfg(feature = "gateway")]
pub(crate) mod labels;
pub(crate) mod legacy_input;
#[cfg(feature = "gateway")]
pub(crate) mod linked_labby;
mod memory;
// These tests drive the stdio bridge, which only exists with the gateway.
#[cfg(feature = "gateway")]
mod interceptors;
#[cfg(all(test, feature = "gateway"))]
mod legacy_input_tests;
pub mod logging;
pub mod meta;
pub(crate) mod native_metadata;
#[cfg(feature = "gateway")]
mod notice_identity;
#[cfg(feature = "gateway")]
pub(crate) mod openai;
pub(crate) mod origin_guard;
pub(crate) mod own_resources;
pub(crate) mod pagination;
#[cfg(all(test, feature = "gateway"))]
mod passed_on_limits_tests;
pub(crate) mod peer_contract;
pub mod peers;
pub(crate) mod permanent_tools;
#[cfg(feature = "gateway")]
pub(crate) mod prompt_execution;
pub mod prompts;
pub(crate) mod provenance;
pub mod registry;
pub(crate) mod resource_errors;
#[cfg(feature = "gateway")]
pub(crate) mod resource_execution;
pub(crate) mod resource_operations;
#[cfg(feature = "gateway")]
pub mod resource_proxy;
pub mod result_format;
pub(crate) mod route_scope;
#[cfg(feature = "gateway")]
mod run_alert;
pub(crate) mod runtime;
pub mod server;
pub mod services;
#[cfg(feature = "gateway")]
pub(crate) mod session_messages;
#[cfg(feature = "gateway")]
pub(crate) mod sign_in;
#[cfg(feature = "skills")]
pub mod skills;
#[cfg(feature = "skills")]
pub(crate) mod skills_directory;
#[cfg(test)]
mod tasks_test_support;
#[cfg(test)]
mod test_server;
#[cfg(feature = "gateway")]
pub(crate) mod tool_execution;
pub(crate) mod tool_tasks;
#[cfg(feature = "gateway")]
pub(crate) mod trace_context;
#[cfg(feature = "gateway")]
pub mod upstream;
#[cfg(all(test, feature = "gateway"))]
mod upstream_error_passthrough_tests;
#[cfg(all(test, feature = "gateway"))]
mod upstream_resource_links_tests;

pub use envelope::{ToolEnvelope, ToolError};
pub use registry::ToolRegistry;

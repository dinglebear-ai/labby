//! Names of Labby's own MCP tools that are not registered services.
//!
//! They sit below the MCP surface so that code which only has to recognize one
//! of these tools does not depend on the surface that serves it.

/// Primary Code Mode tool. It has no static UI but can return a nested upstream MCP App.
pub(crate) const CODE_MODE_TOOL_NAME: &str = "codemode";
/// Read-only Code Mode entry point. The broker enforces upstream annotations.
pub(crate) const CODE_MODE_READ_TOOL_NAME: &str = "codemode_read";
/// Explicit Code Mode MCP App entry point.
pub(crate) const CODE_MODE_UI_TOOL_NAME: &str = "codemode_ui";
/// Text-only management tool for the Lab-owned MCP App surface.
pub(crate) const MCP_APP_TOOL_NAME: &str = "mcp_app";
/// Lab-owned server process log viewer tool name.
pub(crate) const SERVER_LOGS_TOOL_NAME: &str = "server_logs";
/// Lab-owned MCP App entry point for adding a gateway upstream.
pub(crate) const ADD_SERVER_TOOL_NAME: &str = "add_server";
/// Lab-owned MCP App entry point for live gateway upstream status.
pub(crate) const GATEWAY_STATUS_TOOL_NAME: &str = "gateway_status";
/// Lab-owned MCP App entry point for schema-backed runtime settings.
pub(crate) const SETTINGS_TOOL_NAME: &str = "settings";
/// Messages between agent sessions.
#[cfg(feature = "gateway")]
pub(crate) const SESSION_MESSAGES_TOOL_NAME: &str = "messages";

/// Tools of the OpenAI extension (`crate::mcp::openai`).
#[cfg(feature = "gateway")]
pub(crate) const OPENAI_HOME_TOOL: &str = "labby_home";
#[cfg(feature = "gateway")]
pub(crate) const OPENAI_OPEN_FILE_TOOL: &str = "labby_open_file";
#[cfg(feature = "gateway")]
pub(crate) const OPENAI_MENTIONS_TOOL: &str = "labby_mentions";

/// Whether `name` is one of the OpenAI extension's tools.
#[cfg(feature = "gateway")]
pub(crate) fn is_openai_tool(name: &str) -> bool {
    matches!(
        name,
        OPENAI_HOME_TOOL | OPENAI_OPEN_FILE_TOOL | OPENAI_MENTIONS_TOOL
    )
}

/// Conservatively reserve every Labby-owned non-upstream Tool identity.
///
/// This is visibility-independent: a hidden product Tool still cannot be
/// impersonated by a regular upstream route.
#[cfg(feature = "gateway")]
pub(crate) fn is_reserved_non_upstream_tool_name(name: &str) -> bool {
    matches!(
        name,
        CODE_MODE_TOOL_NAME
            | CODE_MODE_READ_TOOL_NAME
            | CODE_MODE_UI_TOOL_NAME
            | MCP_APP_TOOL_NAME
            | ADD_SERVER_TOOL_NAME
            | GATEWAY_STATUS_TOOL_NAME
            | SETTINGS_TOOL_NAME
            | SESSION_MESSAGES_TOOL_NAME
    ) || is_openai_tool(name)
}

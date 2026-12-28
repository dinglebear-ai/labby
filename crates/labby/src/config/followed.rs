//! The settings that a Labby can take from the main Labby it joined, and
//! whether this one does. See `dispatch/agent_host/shared_settings.rs`.

use std::sync::{Mutex, PoisonError};

use crate::dispatch::error::ToolError;

/// The switch that agents hear of at once.
pub const ACP_V2: &str = "agent_host.acp_v2";
/// Read when the agent host starts.
pub const IDLE_STOP: &str = "agent_host.idle_stop_minutes";

/// The settings that are shared.
pub const SETTINGS: &[&str] = &[
    ACP_V2,
    IDLE_STOP,
    "code_mode.max_log_bytes",
    "code_mode.max_log_entries",
    "code_mode.max_programmatic_response_bytes",
    "code_mode.max_response_bytes",
    "code_mode.max_response_tokens",
    "code_mode.max_source_bytes",
    "code_mode.timeout_ms",
    "code_mode.token_estimate_divisor",
    "code_mode.trace_params",
    "gateway.auto_reconnect",
    "mcp_apps.add_server",
    "mcp_apps.gateway_status",
    "mcp_apps.manager",
    "mcp_apps.server_logs",
    "mcp_apps.settings",
    "mcp_apps.skill_library",
    "upstream_relay_timeout_ms",
    "upstream_request_timeout_ms",
];

/// The Labby whose settings this process takes now, by name.
static FOLLOWED: Mutex<Option<String>> = Mutex::new(None);

/// Set whose settings this process takes.
pub fn set(labby: Option<String>) {
    *FOLLOWED.lock().unwrap_or_else(PoisonError::into_inner) = labby;
}

/// Refuse to change one of the settings `names` here while they come from
/// another Labby, since the next exchange with it would take the change back.
pub fn may_change(names: &[&str]) -> Result<(), ToolError> {
    let followed = FOLLOWED.lock().unwrap_or_else(PoisonError::into_inner);
    refused(followed.as_deref(), names).map_or(Ok(()), Err)
}

fn refused(followed: Option<&str>, names: &[&str]) -> Option<ToolError> {
    let labby = followed?;
    let name = names.iter().find(|name| SETTINGS.contains(name))?;
    Some(ToolError::Conflict {
        message: format!(
            "`{name}` comes from {labby}: change it there. To have settings of its own here, turn that off under Settings, Agent accounts, or run `labby auth account relay settings own`"
        ),
        existing_id: labby.to_owned(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_shared_setting_is_changed_where_it_comes_from() {
        let names = ["mcp.port", "code_mode.timeout_ms"];
        let error = refused(Some("tower"), &names).unwrap();
        assert_eq!(error.kind(), "conflict");
        let said = error.user_message();
        assert!(
            said.contains("`code_mode.timeout_ms` comes from tower"),
            "{said}"
        );
        assert!(refused(None, &names).is_none());
        assert!(refused(Some("tower"), &["mcp.port", "code_mode.enabled"]).is_none());
    }
}

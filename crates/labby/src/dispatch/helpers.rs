//! Shared dispatch helpers used across all service modules.
//!
//! Those that need only the settings and the installation live in `labby-core`.

use labby_primitives::action::ActionSpec;
use serde_json::Value;

use crate::dispatch::error::ToolError;

pub use labby_core::helpers::*;

/// Build the standard `help` response payload for a service.
///
/// Produces the canonical `{ service, actions: [...] }` shape returned by every
/// service dispatcher when `action == "help"`.
pub fn help_payload(service: &str, actions: &[ActionSpec]) -> Value {
    serde_json::json!({
        "service": service,
        "actions": actions.iter().map(|spec| crate::catalog::ActionEntry::from(spec).dispatch_value("name")).collect::<Vec<_>>(),
    })
}

/// Return the schema for one named action.
///
/// Used to implement the `"schema"` built-in action in every service dispatcher.
/// Returns `ToolError::UnknownAction` if `action_name` is not in `actions`.
pub fn action_schema(actions: &[ActionSpec], action_name: &str) -> Result<Value, ToolError> {
    let spec = actions
        .iter()
        .find(|a| a.name == action_name)
        .ok_or_else(|| ToolError::UnknownAction {
            message: format!("no schema for unknown action `{action_name}`"),
            valid: actions.iter().map(|a| a.name.to_string()).collect(),
            hint: None,
        })?;
    Ok(crate::catalog::ActionEntry::from(spec).dispatch_value("action"))
}

/// Refuse an action that `service` does not have.
///
/// For services that decide a caller's authority from the action's name: they
/// ask this first, so that a mistyped action is reported as one and not as
/// something the caller may not do. `help` and `schema` belong to every service.
pub(crate) fn require_known_action(
    service: &str,
    actions: &[ActionSpec],
    action: &str,
) -> Result<(), ToolError> {
    let bare = action
        .strip_prefix(service)
        .and_then(|rest| rest.strip_prefix('.'))
        .unwrap_or(action);
    if matches!(bare, "help" | "schema") || actions.iter().any(|spec| spec.name == action) {
        return Ok(());
    }
    Err(ToolError::UnknownAction {
        message: format!("unknown action `{action}` for service `{service}`"),
        valid: actions
            .iter()
            .map(|spec| spec.name)
            .chain(["help", "schema"])
            .map(str::to_owned)
            .collect(),
        hint: None,
    })
}

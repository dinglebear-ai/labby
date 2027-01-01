//! Restarting Labby for settings that only hold after a restart, and putting
//! the old values back when Labby cannot be reached with the new ones.
//!
//! A change through Settings remembers the value from before it in a `Record`.
//! The restart is an exit that systemd answers by starting Labby again, which
//! needs no root. The process that starts next is on trial: unless somebody who
//! reached it says so (`confirm`) in time, it puts the old values back and
//! restarts once more. If it does not even get that far, the start after it puts
//! them back first ([`before_start`]), before anything reads them.
//!
//! See `docs/design/SETTINGS_RESTART.md`.

use std::collections::BTreeMap;
use std::path::Path;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::dispatch::error::ToolError;

mod guard;
mod record;
mod running;
mod start;

pub(super) use guard::{Files, before_write};
pub(super) use record::lock;
use record::{Place, remember};
pub(crate) use running::{Running, exit_code, requested};
use running::{changeable, check_listen};
pub(super) use running::{confirm, restart, state};
pub use start::before_start;

/// The exit code that has systemd start Labby again.
const AGAIN: u8 = 75;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum RestartPhase {
    /// Everything that is saved holds.
    None,
    /// Saved settings wait for a restart.
    Saved,
    /// Labby restarts once nothing runs.
    Waiting,
    /// Labby is about to stop.
    Restarting,
    /// Labby restarted, and nobody has confirmed yet that it can be reached.
    Trying,
    /// Nobody confirmed in time, or Labby did not start. The old values hold.
    Undone,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct SettingsRestartState {
    pub phase: RestartPhase,
    /// Names this change for `settings.restart.confirm`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    /// The settings that changed.
    pub settings: Vec<String>,
    /// Whether Labby can restart itself.
    pub can_restart: bool,
    /// Why it cannot, or why the last attempt came to nothing.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    /// What runs, and has to end first.
    #[serde(skip_serializing_if = "BTreeMap::is_empty", default)]
    pub running: BTreeMap<String, usize>,
    /// How long is left to confirm.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub seconds_left: Option<u64>,
}

/// The folder that holds the record, `.env` and config.toml.
fn root() -> Result<std::path::PathBuf, ToolError> {
    let path = crate::config::dotenv_path().map_err(internal)?;
    Ok(path.parent().unwrap_or(Path::new(".")).to_path_buf())
}

fn internal(error: impl std::fmt::Display) -> ToolError {
    ToolError::internal_message(format!("settings restart: {error:#}"))
}

/// Turn a remembered config.toml value back into one that can be written.
fn scalar(value: Option<&Value>) -> Option<crate::config::ConfigScalarValue> {
    use crate::config::ConfigScalarValue as Scalar;
    Some(match value {
        None | Some(Value::Null) => Scalar::UnsetOptional,
        Some(Value::Bool(value)) => Scalar::Bool(*value),
        Some(Value::Number(value)) => Scalar::I64(value.as_i64()?),
        Some(Value::String(value)) => Scalar::String(value.clone()),
        Some(Value::Array(values)) => Scalar::StringList(
            values
                .iter()
                .map(|value| value.as_str().map(str::to_owned))
                .collect::<Option<_>>()?,
        ),
        Some(Value::Object(_)) => return None,
    })
}

#[cfg(test)]
mod tests;

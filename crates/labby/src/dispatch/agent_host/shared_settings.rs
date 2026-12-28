//! Settings that a person's other Labbys take from their main one, over the
//! [relay](super::relay).
//!
//! The main Labby sends what its `config.toml` says of the settings in
//! [`SETTINGS`], with each `sync`. A machine whose owner chose to follow it
//! writes them to its own `config.toml`, so they hold while the main Labby is
//! away and apply the way any change to that file does. A setting that is left
//! out there is left out here too.
//!
//! The list is closed, on both sides: nothing that says where a machine keeps
//! its files, how it is reached, what runs on it, who may use it, or that is
//! secret, crosses the relay. Neither does a switch that Labby's own settings
//! page asks to confirm.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;

use serde_json::Value;

use crate::config::{ConfigScalarPatch, ConfigScalarValue};
use crate::dispatch::error::ToolError;

/// What the main Labby has of each setting; `null` for one it leaves out.
pub type Given = BTreeMap<String, Value>;

/// The switch that agents hear of at once.
pub(super) const ACP_V2: &str = "agent_host.acp_v2";
/// Read when the agent host starts.
const IDLE_STOP: &str = "agent_host.idle_stop_minutes";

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

/// What [`SharedSettings::take`] did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Taken {
    /// The settings that are others now.
    pub changed: Vec<&'static str>,
    /// Those of them that count from this Labby's next start.
    pub at_restart: Vec<&'static str>,
    /// Those that this Labby cannot use, each with the reason.
    pub refused: Vec<String>,
}

/// One Labby's `config.toml`, as far as it is shared.
#[derive(Clone)]
pub struct SharedSettings {
    file: PathBuf,
    /// Offers agents ACP v2, or stops that, without a restart.
    offer_acp_v2: Arc<dyn Fn(bool) + Send + Sync>,
    /// See [`Self::hold`].
    choice: Arc<tokio::sync::Mutex<()>>,
}

/// While this is held, whose settings are taken here does not change.
pub(super) type Held = tokio::sync::OwnedMutexGuard<()>;

impl SharedSettings {
    pub fn new(file: PathBuf, offer_acp_v2: Arc<dyn Fn(bool) + Send + Sync>) -> Self {
        Self {
            file,
            offer_acp_v2,
            choice: Arc::default(),
        }
    }

    /// To be held from reading whose settings are taken until they are, and by
    /// whoever changes that. So once a person has stopped it, nothing that was
    /// under way still writes.
    pub(super) async fn hold(&self) -> Held {
        Arc::clone(&self.choice).lock_owned().await
    }

    /// What this Labby's file says now.
    pub async fn given(&self) -> Result<Given, String> {
        let file = self.file.clone();
        let read = tokio::task::spawn_blocking(move || match std::fs::read_to_string(&file) {
            Ok(text) => given(&text),
            // Labby runs without one, on its built-in settings.
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => given(""),
            Err(error) => Err(format!("config.toml cannot be read: {error}")),
        });
        read.await.unwrap_or_else(|_| Err("it panicked".into()))
    }

    /// Make this Labby's settings those of the main one. What the main Labby
    /// does not say, or this one does not know, stays.
    pub(super) async fn take(&self, given: Given, held: Held) -> Result<Taken, String> {
        let here = self.given().await?;
        let mut taken = Taken::default();
        let mut patches = Vec::new();
        for &name in SETTINGS {
            let Some(value) = given.get(name) else {
                continue;
            };
            if here.get(name) == Some(value) {
                continue;
            }
            match patch(name, value) {
                Ok(patch) => patches.push((name, patch)),
                Err(why) => taken.refused.push(format!("{name}: {why}")),
            }
        }
        if patches.is_empty() {
            return Ok(taken);
        }
        let (file, offer_acp_v2) = (self.file.clone(), Arc::clone(&self.offer_acp_v2));
        let written = tokio::task::spawn_blocking(move || {
            // Also when nobody waits for this any more.
            let _held = held;
            let write = |patches: &[ConfigScalarPatch]| {
                crate::config::patch_config_scalars(&file, patches)
                    .map(|outcome| outcome.config.agent_host.acp_v2)
                    .map_err(|error| format!("{error:#}"))
            };
            let all: Vec<_> = patches.iter().map(|(_, patch)| patch.clone()).collect();
            let (mut changed, mut refused) = (Vec::new(), Vec::new());
            let mut acp_v2 = write(&all).ok();
            if acp_v2.is_some() {
                changed.extend(patches.into_iter().map(|(name, _)| name));
            } else {
                // One that this version refuses does not hold up the others.
                for (name, patch) in patches {
                    match write(std::slice::from_ref(&patch)) {
                        Ok(offer) => {
                            changed.push(name);
                            acp_v2 = Some(offer);
                        }
                        Err(why) => refused.push(format!("{name}: {why}")),
                    }
                }
            }
            if let Some(offer) = acp_v2.filter(|_| changed.contains(&ACP_V2)) {
                offer_acp_v2(offer);
            }
            (changed, refused)
        });
        let (changed, refused): (Vec<&'static str>, Vec<String>) =
            written.await.map_err(|_| "it panicked".to_owned())?;
        taken.at_restart = (changed.iter().copied())
            .filter(|name| *name == IDLE_STOP)
            .collect();
        taken.changed = changed;
        taken.refused.extend(refused);
        Ok(taken)
    }
}

fn given(text: &str) -> Result<Given, String> {
    // The parser's own message can quote a line, which can hold a secret.
    let table: toml::Table = text.parse().map_err(|_| "config.toml is not valid TOML")?;
    let look = |name: &str| {
        let mut parts = name.split('.');
        let first = table.get(parts.next()?)?;
        let found = parts.try_fold(first, |value, part| value.get(part))?;
        serde_json::to_value(found).ok()
    };
    let settings = SETTINGS.iter();
    Ok(settings
        .map(|name| ((*name).to_owned(), look(name).unwrap_or_default()))
        .collect())
}

/// `value` for the setting `name`, held to what the settings page allows.
fn patch(name: &'static str, value: &Value) -> Result<ConfigScalarPatch, String> {
    if value.is_null() {
        return Ok(ConfigScalarPatch::new(
            name,
            ConfigScalarValue::UnsetOptional,
        ));
    }
    if let Some(patch) = crate::dispatch::setup::patch_for_key(name, value) {
        return patch.map_err(|error| error.user_message().to_owned());
    }
    let value = match (value.as_bool(), value.as_i64()) {
        (Some(on), _) if name != IDLE_STOP => ConfigScalarValue::Bool(on),
        (_, Some(number)) if name == IDLE_STOP && number > 0 => ConfigScalarValue::I64(number),
        _ => return Err("the value is of another kind".into()),
    };
    Ok(ConfigScalarPatch::new(name, value))
}

/// Refuse to change `names` here while they come from another Labby, since the
/// next `sync` would take the change back.
pub(crate) async fn may_change(names: &[&str]) -> Result<(), ToolError> {
    let Some(name) = names.iter().find(|name| SETTINGS.contains(name)) else {
        return Ok(());
    };
    let Some(relay) = super::relay::installation_relay() else {
        return Ok(());
    };
    match relay.settings_from().await? {
        None => Ok(()),
        Some(labby) => Err(ToolError::Conflict {
            message: format!(
                "`{name}` comes from {labby}: change it there. To have settings of its own here, turn that off under Settings, Agent accounts, or run `labby auth account relay settings own`"
            ),
            existing_id: labby,
        }),
    }
}

#[cfg(test)]
#[path = "shared_settings/tests.rs"]
mod tests;

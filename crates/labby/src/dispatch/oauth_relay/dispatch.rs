use std::net::IpAddr;
use std::sync::Arc;
use std::time::Duration;

use serde::Deserialize;
use serde_json::Value;
use url::Url;

use crate::dispatch::error::ToolError;
use crate::dispatch::helpers::{action_schema, help_payload, require_str, to_json};
use crate::oauth::public_relay::{
    MachineId, ProbeOutcome, PublicRelayEntry, PublicRelayError, PublicRelayRegistryManager,
    PublicRelayRegistryStore, current_public_relay_manager, probe_target,
};

use super::catalog::ACTIONS;
use super::view::{CheckStatus, Configured, RelayCheck, RelayList, RelaySource, RelayView};

/// How long a check waits for a machine. Longer than a callback does, because
/// the first connection to a sleeping Tailscale peer can take a moment.
const CHECK_TIMEOUT: Duration = Duration::from_secs(3);

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct NoParams {}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct CheckParams {
    machine_id: String,
    #[serde(default)]
    source: Option<RelaySource>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct AddParams {
    machine_id: String,
    target: String,
    #[serde(default)]
    description: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct UpdateParams {
    machine_id: String,
    #[serde(default)]
    target: Option<String>,
    #[serde(default)]
    description: Option<String>,
}

fn parse<T: serde::de::DeserializeOwned>(params: Value) -> Result<T, ToolError> {
    let params = if params.is_null() {
        Value::Object(serde_json::Map::new())
    } else {
        params
    };
    serde_json::from_value(params).map_err(|error| ToolError::InvalidParam {
        message: format!("invalid oauth_relay params: {error}"),
        param: "params".to_string(),
    })
}

/// Taken by value to serve as a `map_err` argument.
#[allow(clippy::needless_pass_by_value)]
fn relay_error(error: PublicRelayError) -> ToolError {
    error.to_tool_error()
}

fn machine_id(value: &str) -> Result<MachineId, ToolError> {
    MachineId::parse(value.trim()).map_err(|_| ToolError::InvalidParam {
        message: "a relay name has letters, digits, `-` and `_`, and at most 64 of them"
            .to_string(),
        param: "machine_id".to_string(),
    })
}

/// The target URL for what was typed: a full URL as it is, or the one callback
/// address a Tailscale IP can stand for. The registry validates the result.
fn target_url(machine_id: &MachineId, target: &str) -> Result<String, ToolError> {
    let invalid = |message: &str| ToolError::InvalidParam {
        message: message.to_string(),
        param: "target".to_string(),
    };
    let target = target.trim();
    let url = if target.contains("://") {
        target.to_string()
    } else {
        if target.parse::<IpAddr>().is_err() {
            return Err(invalid(
                "the target is the machine's Tailscale IP, such as 100.99.0.1",
            ));
        }
        format!("http://{target}:38935/callback/{machine_id}")
    };
    let entry = PublicRelayEntry::new(machine_id.clone(), url.clone(), None, false);
    match entry.target() {
        Ok(_) => Ok(url),
        Err(error) if target.contains("://") => Err(invalid(&error.to_string())),
        Err(_) => Err(invalid(
            "that is not a Tailscale IP; those are 100.64.0.0 to 100.127.255.255",
        )),
    }
}

fn blank_to_none(value: String) -> Option<String> {
    let value = value.trim();
    (!value.is_empty()).then(|| value.to_string())
}

/// The registry this process works on.
struct Registry {
    manager: Arc<PublicRelayRegistryManager>,
    /// Whether callbacks are served from this very registry. Outside the
    /// server a change only reaches the file.
    live: bool,
}

impl Registry {
    async fn open(live: Option<Arc<PublicRelayRegistryManager>>) -> Result<Self, ToolError> {
        if let Some(manager) = live {
            return Ok(Self {
                manager,
                live: true,
            });
        }
        let store = PublicRelayRegistryStore::new(PublicRelayRegistryStore::default_path());
        let manager = PublicRelayRegistryManager::load(store)
            .await
            .map_err(relay_error)?;
        Ok(Self {
            manager: Arc::new(manager),
            live: false,
        })
    }

    async fn list(&self, changed: bool) -> Result<Value, ToolError> {
        let configured = Configured::load().await;
        let snapshot = self.manager.snapshot().await;
        let mut machines = snapshot
            .entries
            .values()
            .map(|entry| RelayView::registered(entry, configured.public_url.as_ref()))
            .collect::<Vec<_>>();
        machines.extend(configured.machines);
        to_json(RelayList {
            machines,
            config_unreadable: configured.unreadable,
            restart_required: changed.then_some(!self.live),
        })
    }
}

/// The checked machine's target, whether the machine is on or off: turning one
/// on is easier to decide once it is known to answer.
async fn stored_target(
    live: Option<Arc<PublicRelayRegistryManager>>,
    id: &str,
    source: RelaySource,
) -> Result<Url, ToolError> {
    let unknown = || ToolError::Sdk {
        sdk_kind: "not_found".to_string(),
        message: "no relay machine has that name".to_string(),
    };
    match source {
        RelaySource::Registry => {
            let id = machine_id(id)?;
            let registry = Registry::open(live).await?;
            let entry = registry.manager.entry(&id).await.ok_or_else(unknown)?;
            Ok(entry.target().map_err(relay_error)?.url().clone())
        }
        RelaySource::Config => Configured::load()
            .await
            .machines
            .into_iter()
            .find(|view| view.machine.machine_id == id.trim())
            .ok_or_else(unknown)?
            .target_url
            .and_then(|url| Url::parse(&url).ok())
            .ok_or_else(|| ToolError::Sdk {
                sdk_kind: "relay_invalid_target".to_string(),
                message: "the target set for this machine in config.toml is not a usable URL"
                    .to_string(),
            }),
    }
}

/// Which machine a check is about. Without a source it is the registered one of
/// that name, or else the one set in config.toml.
async fn checked_target(
    live: Option<Arc<PublicRelayRegistryManager>>,
    id: &str,
    source: Option<RelaySource>,
) -> Result<(RelaySource, Url), ToolError> {
    if let Some(source) = source {
        return Ok((source, stored_target(live, id, source).await?));
    }
    match stored_target(live, id, RelaySource::Registry).await {
        Ok(url) => Ok((RelaySource::Registry, url)),
        Err(missing) if matches!(missing.kind(), "not_found" | "invalid_param") => {
            match stored_target(None, id, RelaySource::Config).await {
                Err(error) if error.kind() == "not_found" => Err(missing),
                found => Ok((RelaySource::Config, found?)),
            }
        }
        Err(error) => Err(error),
    }
}

async fn check(url: &Url) -> Result<(CheckStatus, String), ToolError> {
    let (Some(host), Some(port)) = (url.host_str(), url.port_or_known_default()) else {
        return Err(ToolError::Sdk {
            sdk_kind: "relay_invalid_target".to_string(),
            message: "the target of this machine names no host and port".to_string(),
        });
    };
    Ok(match probe_target(host, port, CHECK_TIMEOUT).await {
        ProbeOutcome::Answering => (
            CheckStatus::Answering,
            format!("It answers at {host}, port {port}. A sign-in there can receive its callback."),
        ),
        ProbeOutcome::NotListening(_) => (
            CheckStatus::NotListening,
            format!(
                "{host} is up, but nothing listens on port {port}. That is normal while no sign-in is waiting there: start one, then check again."
            ),
        ),
        ProbeOutcome::TimedOut => (
            CheckStatus::Unreachable,
            format!(
                "{host} did not answer within {} seconds. See whether the machine is on and connected to the same network as this Labby.",
                CHECK_TIMEOUT.as_secs()
            ),
        ),
        ProbeOutcome::Unreachable(error) => (
            CheckStatus::Unreachable,
            format!("This Labby cannot reach {host}: {error}."),
        ),
    })
}

/// Standard dispatch: works on the running server's registry when there is one.
pub async fn dispatch(action: &str, params: Value) -> Result<Value, ToolError> {
    dispatch_with_manager(current_public_relay_manager(), action, params).await
}

/// Dispatch on `live`, the registry callbacks are served from, or without one
/// on the registry file.
pub async fn dispatch_with_manager(
    live: Option<Arc<PublicRelayRegistryManager>>,
    action: &str,
    params: Value,
) -> Result<Value, ToolError> {
    match action {
        "help" => Ok(help_payload("oauth_relay", ACTIONS)),
        "schema" => {
            let action = require_str(&params, "action")?;
            action_schema(ACTIONS, action)
        }
        "oauth_relay.list" => {
            let NoParams {} = parse(params)?;
            Registry::open(live).await?.list(false).await
        }
        "oauth_relay.check" => {
            let params: CheckParams = parse(params)?;
            let (source, url) = checked_target(live, &params.machine_id, params.source).await?;
            let (status, message) = check(&url).await?;
            to_json(RelayCheck {
                machine_id: params.machine_id.trim().to_string(),
                source,
                status,
                message,
            })
        }
        "oauth_relay.add" => {
            let params: AddParams = parse(params)?;
            let id = machine_id(&params.machine_id)?;
            let target = target_url(&id, &params.target)?;
            let description = params.description.and_then(blank_to_none);
            let registry = Registry::open(live).await?;
            registry
                .manager
                .insert(PublicRelayEntry::new(id, target, description, false))
                .await
                .map_err(relay_error)?;
            registry.list(true).await
        }
        "oauth_relay.update" => {
            let params: UpdateParams = parse(params)?;
            let id = machine_id(&params.machine_id)?;
            let target = params
                .target
                .map(|target| target_url(&id, &target))
                .transpose()?;
            let registry = Registry::open(live).await?;
            registry
                .manager
                .edit(&id, target, params.description.map(blank_to_none))
                .await
                .map_err(relay_error)?;
            registry.list(true).await
        }
        "oauth_relay.enable" | "oauth_relay.disable" => {
            let id = machine_id(require_str(&params, "machine_id")?)?;
            let registry = Registry::open(live).await?;
            registry
                .manager
                .set_disabled(&id, action == "oauth_relay.disable")
                .await
                .map_err(relay_error)?;
            registry.list(true).await
        }
        "oauth_relay.remove" => {
            let id = machine_id(require_str(&params, "machine_id")?)?;
            let registry = Registry::open(live).await?;
            registry.manager.remove(&id).await.map_err(relay_error)?;
            registry.list(true).await
        }
        unknown => Err(ToolError::UnknownAction {
            message: format!("unknown action `{unknown}` for service `oauth_relay`"),
            valid: ACTIONS
                .iter()
                .map(|action| action.name.to_string())
                .collect(),
            hint: None,
        }),
    }
}

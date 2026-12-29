use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::config::skill_sources::GitSkillSourceConfig;
use crate::dispatch::error::ToolError;
use crate::dispatch::helpers::{action_schema, help_payload, require_str, to_json};
use crate::skills::git_sources::{self, SourceStatus, SyncRequestError};

use super::catalog::ACTIONS;
use super::config_write::{self, EditError, Exposure};

/// Every list-shaped result.
#[derive(Debug, Serialize)]
struct SourceList {
    sources: Vec<SourceStatus>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct SyncParams {
    #[serde(default)]
    name: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct AddParams {
    name: String,
    url: String,
    #[serde(default, rename = "ref")]
    git_ref: Option<String>,
    #[serde(default)]
    root: Option<String>,
    #[serde(default)]
    path: Option<String>,
    #[serde(default)]
    interval_secs: Option<u64>,
    #[serde(default)]
    expose_skills: Option<Vec<String>>,
    #[serde(default)]
    expose_agents: Option<Vec<String>>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ExposeParams {
    name: String,
    #[serde(default, deserialize_with = "given")]
    skills: Exposure,
    #[serde(default, deserialize_with = "given")]
    agents: Exposure,
    hooks: Option<config_write::HookChoice>,
}

/// Tell a `null`, which goes back to the default, from a field left out.
fn given<'de, D: serde::Deserializer<'de>>(value: D) -> Result<Exposure, D::Error> {
    Option::deserialize(value).map(Some)
}

fn parse<T: serde::de::DeserializeOwned>(params: Value) -> Result<T, ToolError> {
    let params = if params.is_null() {
        Value::Object(serde_json::Map::new())
    } else {
        params
    };
    serde_json::from_value(params).map_err(|error| ToolError::InvalidParam {
        message: format!("invalid skill_sources params: {error}"),
        param: "params".to_string(),
    })
}

fn blank_to_none(value: Option<String>) -> Option<String> {
    value
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
}

async fn list() -> Result<Value, ToolError> {
    listed(git_sources::statuses()).await
}

async fn listed(sources: Vec<SourceStatus>) -> Result<Value, ToolError> {
    #[cfg(feature = "gateway")]
    let sources = with_upstreams(sources).await;
    to_json(SourceList { sources })
}

#[cfg(feature = "gateway")]
async fn with_upstreams(mut sources: Vec<SourceStatus>) -> Vec<SourceStatus> {
    if sources.iter().any(|source| !source.servers.is_empty())
        && let Some(manager) = labby_gateway::gateway::current_gateway_manager()
    {
        let config = manager.current_config().await;
        for source in &mut sources {
            crate::plugin_servers::find_upstreams(&mut source.servers, &config.upstream);
        }
    }
    sources
}

fn sync_error(error: SyncRequestError) -> ToolError {
    match error {
        SyncRequestError::UnknownSource(name) => ToolError::Sdk {
            sdk_kind: "not_found".to_string(),
            message: format!("no git skill source is named `{name}`"),
        },
        SyncRequestError::UnknownSkill(name) => ToolError::Sdk {
            sdk_kind: "not_found".to_string(),
            message: format!("that source serves no skill named `{name}`"),
        },
        SyncRequestError::NotRunning => ToolError::Sdk {
            sdk_kind: "unavailable".to_string(),
            message: "git skill sources run only in the Labby server".to_string(),
        },
    }
}

fn edit_error(error: EditError) -> ToolError {
    match error {
        EditError::Invalid(message) => ToolError::InvalidParam {
            message,
            param: "params".to_string(),
        },
        EditError::NotFound => ToolError::Sdk {
            sdk_kind: "not_found".to_string(),
            message: "no git skill source has that name".to_string(),
        },
        EditError::Host(error) => ToolError::Sdk {
            sdk_kind: "internal_error".to_string(),
            message: format!("could not update config.toml: {error}"),
        },
    }
}

/// Run a blocking config edit, then apply the result to the running process.
async fn edit(
    apply: impl FnOnce(
        &std::path::Path,
    ) -> Result<crate::config::skill_sources::SkillsPreferences, EditError>
    + Send
    + 'static,
) -> Result<(), ToolError> {
    let path = crate::config::config_toml_path().map_err(|error| ToolError::Sdk {
        sdk_kind: "internal_error".to_string(),
        message: format!("could not locate config.toml: {error}"),
    })?;
    // Write and apply as one step, so a slower request can never apply its
    // older snapshot after a newer edit was written and applied. The config
    // watcher applies the same change from disk; applying it here too makes
    // the result visible immediately and is a no-op the second time.
    static EDITS: std::sync::Mutex<()> = std::sync::Mutex::new(());
    tokio::task::spawn_blocking(move || {
        let _held = EDITS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let prefs = apply(&path)?;
        git_sources::reconfigure(&prefs);
        Ok::<_, EditError>(())
    })
    .await
    .map_err(|error| ToolError::Sdk {
        sdk_kind: "internal_error".to_string(),
        message: format!("config edit worker failed: {error}"),
    })?
    .map_err(edit_error)
}

pub async fn dispatch(action: &str, params: Value) -> Result<Value, ToolError> {
    match action {
        "help" => Ok(help_payload("skill_sources", ACTIONS)),
        "schema" => {
            let action = require_str(&params, "action")?;
            action_schema(ACTIONS, action)
        }
        "skill_sources.list" => list().await,
        "skill_sources.sync" => {
            let params: SyncParams = parse(params)?;
            let name = blank_to_none(params.name);
            let sources = git_sources::sync_now(name.as_deref())
                .await
                .map_err(sync_error)?;
            listed(sources).await
        }
        "skill_sources.read" => {
            let source = require_str(&params, "name")?.trim().to_string();
            let skill = require_str(&params, "skill")?.trim().to_string();
            let readout =
                tokio::task::spawn_blocking(move || git_sources::read_skill(&source, &skill))
                    .await
                    .map_err(|error| ToolError::Sdk {
                        sdk_kind: "internal_error".to_string(),
                        message: format!("skill read worker failed: {error}"),
                    })?
                    .map_err(sync_error)?;
            to_json(readout)
        }
        "skill_sources.add" => {
            let params: AddParams = parse(params)?;
            let source = GitSkillSourceConfig {
                name: params.name.trim().to_string(),
                url: params.url.trim().to_string(),
                git_ref: blank_to_none(params.git_ref),
                root: blank_to_none(params.root),
                // An explicit empty path selects the repository root; only an
                // omitted path searches for skill folders.
                path: params.path.map(|path| path.trim().to_string()),
                interval_secs: params.interval_secs,
                expose_skills: params.expose_skills,
                expose_agents: params.expose_agents,
                expose_hooks: Vec::new(),
            };
            edit(move |path| config_write::upsert(path, &source)).await?;
            list().await
        }
        "skill_sources.expose" => {
            let ExposeParams {
                name,
                skills,
                agents,
                hooks,
            } = parse(params)?;
            if skills.is_none() && agents.is_none() && hooks.is_none() {
                return Err(ToolError::MissingParam {
                    message: "give `skills`, `agents`, or `hooks`".to_string(),
                    param: "skills".to_string(),
                });
            }
            edit(move |path| config_write::expose(path, name.trim(), skills, agents, hooks))
                .await?;
            list().await
        }
        "skill_sources.remove" => {
            let name = require_str(&params, "name")?.trim().to_string();
            edit(move |path| config_write::remove(path, &name)).await?;
            list().await
        }
        unknown => Err(ToolError::UnknownAction {
            message: format!("unknown action `{unknown}` for service `skill_sources`"),
            valid: ACTIONS
                .iter()
                .map(|action| action.name.to_string())
                .collect(),
            hint: None,
        }),
    }
}

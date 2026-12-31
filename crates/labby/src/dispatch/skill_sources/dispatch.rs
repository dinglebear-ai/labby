use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::config::skill_sources::GitSkillSourceConfig;
use crate::dispatch::error::ToolError;
use crate::dispatch::helpers::{action_schema, help_payload, require_str, to_json};
use crate::skills::git_sources::{self, SourceSkill, SourceStatus, SyncRequestError};

use super::catalog::ACTIONS;
use super::config_write::{self, EditError};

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
    path: Option<String>,
    #[serde(default)]
    interval_secs: Option<u64>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct AccessParams {
    name: String,
    skill: String,
    allowed: bool,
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

fn list() -> Result<Value, ToolError> {
    to_json(SourceList {
        sources: git_sources::statuses(),
    })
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
        // The list says what is served meanwhile; nothing here waits for it.
        drop(git_sources::reconfigure(&prefs));
        Ok::<_, EditError>(())
    })
    .await
    .map_err(|error| ToolError::Sdk {
        sdk_kind: "internal_error".to_string(),
        message: format!("config edit worker failed: {error}"),
    })?
    .map_err(edit_error)
}

fn find_skill(source: &str, skill: &str) -> Result<SourceSkill, ToolError> {
    git_sources::find_skill(source, skill).map_err(sync_error)
}

/// Turn one skill on or off, and answer once clients can or cannot load it.
async fn set_agent_access(params: AccessParams) -> Result<SourceSkill, ToolError> {
    let (source, skill) = (params.name.trim(), params.skill.trim());
    find_skill(source, skill)?;
    let edited = (source.to_string(), skill.to_string());
    edit(move |path| config_write::switch_skill(path, &edited.0, &edited.1, params.allowed))
        .await?;
    git_sources::publish_switches()
        .await
        .map_err(|reason| ToolError::Sdk {
            sdk_kind: "conflict".to_string(),
            message: format!(
                "the switch was saved, but Labby still serves the skills it had before: {reason}"
            ),
        })?;
    find_skill(source, skill)
}

/// [`dispatch`] for MCP callers, which are agents: a skill that is turned off
/// does not exist for them, so they can neither read it nor turn it back on.
pub async fn dispatch_for_agent(action: &str, params: Value) -> Result<Value, ToolError> {
    if matches!(
        action,
        "skill_sources.read" | "skill_sources.set_agent_access"
    ) {
        let source = require_str(&params, "name")?.trim();
        let skill = require_str(&params, "skill")?.trim();
        if !find_skill(source, skill)?.agent_access {
            return Err(sync_error(SyncRequestError::UnknownSkill(
                skill.to_string(),
            )));
        }
    }
    let mut result = dispatch(action, params).await?;
    hide_skills_that_are_off(&mut result);
    Ok(result)
}

/// Drop the skills that are turned off from a list of sources.
fn hide_skills_that_are_off(result: &mut Value) {
    let sources = result.get_mut("sources").and_then(Value::as_array_mut);
    for source in sources.into_iter().flatten() {
        if let Some(skills) = source.get_mut("skills").and_then(Value::as_array_mut) {
            skills.retain(|skill| skill["agent_access"] != Value::Bool(false));
        }
    }
}

pub async fn dispatch(action: &str, params: Value) -> Result<Value, ToolError> {
    match action {
        "help" => Ok(help_payload("skill_sources", ACTIONS)),
        "schema" => {
            let action = require_str(&params, "action")?;
            action_schema(ACTIONS, action)
        }
        "skill_sources.list" => list(),
        "skill_sources.sync" => {
            let params: SyncParams = parse(params)?;
            let name = blank_to_none(params.name);
            let sources = git_sources::sync_now(name.as_deref())
                .await
                .map_err(sync_error)?;
            to_json(SourceList { sources })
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
                // An explicit empty path selects the repository root; only an
                // omitted path means "skills/ when present".
                path: params.path.map(|path| path.trim().to_string()),
                interval_secs: params.interval_secs,
                // `upsert` keeps the switches of a source that exists.
                disabled_skills: Default::default(),
            };
            edit(move |path| config_write::upsert(path, &source)).await?;
            list()
        }
        "skill_sources.set_agent_access" => {
            let params: AccessParams = parse(params)?;
            to_json(set_agent_access(params).await?)
        }
        "skill_sources.remove" => {
            let name = require_str(&params, "name")?.trim().to_string();
            edit(move |path| config_write::remove(path, &name)).await?;
            list()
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

#[cfg(test)]
#[path = "dispatch_tests.rs"]
mod tests;

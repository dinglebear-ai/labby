use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::config::skill_sources::GitSkillSourceConfig;
use crate::dispatch::error::ToolError;
use crate::dispatch::helpers::{action_schema, help_payload, require_str, to_json};
use crate::plugin_servers::KeepError;
use crate::skills::git_sources::{self, SourceSkill, SourceStatus, SyncRequestError};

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
    #[serde(default)]
    only_skills: Option<std::collections::BTreeSet<String>>,
    #[serde(default)]
    create: bool,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct KeepServerParams {
    name: String,
    plugin: String,
    server: String,
    #[serde(default)]
    files: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ExposeParams {
    name: String,
    #[serde(default, deserialize_with = "given")]
    skills: Exposure,
    #[serde(default, deserialize_with = "given")]
    agents: Exposure,
}

/// Tell a `null`, which goes back to the default, from a field left out.
fn given<'de, D: serde::Deserializer<'de>>(value: D) -> Result<Exposure, D::Error> {
    Option::deserialize(value).map(Some)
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

async fn list() -> Result<Value, ToolError> {
    listed(git_sources::statuses().await).await
}

async fn listed(sources: Vec<SourceStatus>) -> Result<Value, ToolError> {
    #[cfg(feature = "gateway")]
    let sources = with_upstreams(sources).await?;
    to_json(SourceList { sources })
}

#[cfg(feature = "gateway")]
async fn with_upstreams(mut sources: Vec<SourceStatus>) -> Result<Vec<SourceStatus>, ToolError> {
    if sources.iter().any(|source| !source.servers.is_empty())
        && let Some(manager) = labby_gateway::gateway::current_gateway_manager()
    {
        let config = manager.current_config().await;
        // The file also names what is no upstream's, such as an artifact source's.
        let file = tokio::fs::read_to_string(manager.config_path()).await;
        let file = file
            .ok()
            .and_then(|text| toml::from_str::<Value>(&text).ok());
        let mut configs = vec![to_json(&config)?];
        configs.extend(file);
        for source in &mut sources {
            crate::plugin_servers::find_upstreams(
                &source.name,
                &mut source.servers,
                &config.upstream,
                &configs,
            );
        }
    }
    Ok(sources)
}

/// Remove copies of plugin files that no upstream runs any more.
async fn prune_files() {
    #[cfg(feature = "gateway")]
    if let Some(manager) = labby_gateway::gateway::current_gateway_manager() {
        let upstreams = manager.current_config().await.upstream;
        let prune = move || crate::plugin_servers::prune(&labby_runtime::lab_home(), &upstreams);
        let _done = tokio::task::spawn_blocking(prune).await;
    }
}

fn keep_error(error: KeepError) -> ToolError {
    match error {
        KeepError::NotFound => ToolError::Sdk {
            sdk_kind: "not_found".to_string(),
            message: "no plugin of that source has that server".to_string(),
        },
        KeepError::Changed => ToolError::Sdk {
            sdk_kind: "conflict".to_string(),
            message: "the plugin has changed since it was listed; look at it again".to_string(),
        },
        KeepError::Failed(reason) => ToolError::Sdk {
            sdk_kind: "internal_error".to_string(),
            message: format!("Labby cannot run it: {reason}"),
        },
    }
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
        EditError::ByPattern { agent, pattern } => ToolError::Sdk {
            sdk_kind: "conflict".to_string(),
            message: format!(
                "`{pattern}` in `expose_agents` gives `{agent}` to chats; change that with `skill_sources.expose`"
            ),
        },
        EditError::Exists(name) => ToolError::Conflict {
            message: format!("a git skill source is already named `{name}`"),
            existing_id: name,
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

/// Use more of a source, adding it when there is none of its name, and answer
/// once its skills can or cannot be loaded. For the `discover` service.
pub(crate) async fn pick(
    source: GitSkillSourceConfig,
    picked: config_write::Picked,
) -> Result<String, ToolError> {
    let (named, name) = std::sync::mpsc::channel();
    edit(move |path| {
        let (prefs, name) = config_write::pick(path, &source, &picked)?;
        drop(named.send(name));
        Ok(prefs)
    })
    .await?;
    let name = name
        .try_recv()
        .map_err(|_| ToolError::internal_message("the source has no name"))?;
    // The first fetch of a new source; one that is there has its files.
    let status = git_sources::sync_now(Some(&name))
        .await
        .map_err(sync_error)?;
    let failed = status.into_iter().find(|source| source.commit.is_none());
    if let Some(reason) = failed.and_then(|source| source.last_error) {
        return Err(ToolError::Sdk {
            sdk_kind: "upstream_error".to_string(),
            message: format!("it is in Stash, but its files could not be fetched: {reason}"),
        });
    }
    git_sources::publish_switches()
        .await
        .map_err(|reason| ToolError::Sdk {
            sdk_kind: "conflict".to_string(),
            message: format!("it is in Stash, but Labby does not serve it yet: {reason}"),
        })?;
    Ok(name)
}

async fn find_skill(source: &str, skill: &str) -> Result<SourceSkill, ToolError> {
    let (source, skill) = (source.to_string(), skill.to_string());
    tokio::task::spawn_blocking(move || git_sources::find_skill(&source, &skill))
        .await
        .map_err(|error| ToolError::Sdk {
            sdk_kind: "internal_error".to_string(),
            message: format!("skill lookup worker failed: {error}"),
        })?
        .map_err(sync_error)
}

/// Turn one skill on or off, and answer once clients can or cannot load it.
async fn set_agent_access(params: AccessParams) -> Result<SourceSkill, ToolError> {
    let (source, skill) = (params.name.trim(), params.skill.trim());
    find_skill(source, skill).await?;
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
    find_skill(source, skill).await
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
        if !find_skill(source, skill).await?.agent_access {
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
            let create = params.create;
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
                // `upsert` keeps the switches of a source that exists.
                disabled_skills: Default::default(),
                only_skills: params.only_skills,
            };
            edit(move |path| config_write::upsert(path, &source, create)).await?;
            list().await
        }
        "skill_sources.expose" => {
            let ExposeParams {
                name,
                skills,
                agents,
            } = parse(params)?;
            if skills.is_none() && agents.is_none() {
                return Err(ToolError::MissingParam {
                    message: "give `skills`, `agents`, or both".to_string(),
                    param: "skills".to_string(),
                });
            }
            edit(move |path| config_write::expose(path, name.trim(), skills, agents)).await?;
            list().await
        }
        "skill_sources.keep_server" => {
            let KeepServerParams {
                name,
                plugin,
                server,
                files,
            } = parse(params)?;
            // Before the copy, which no upstream runs yet.
            prune_files().await;
            let keep =
                move || git_sources::keep_server(name.trim(), &plugin, &server, files.as_deref());
            tokio::task::spawn_blocking(keep)
                .await
                .map_err(|error| ToolError::Sdk {
                    sdk_kind: "internal_error".to_string(),
                    message: format!("copy worker failed: {error}"),
                })?
                .map_err(keep_error)?;
            list().await
        }
        "skill_sources.set_agent_access" => {
            let params: AccessParams = parse(params)?;
            to_json(set_agent_access(params).await?)
        }
        "skill_sources.remove" => {
            let name = require_str(&params, "name")?.trim().to_string();
            edit(move |path| config_write::remove(path, &name)).await?;
            prune_files().await;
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

#[cfg(test)]
#[path = "dispatch_tests.rs"]
mod tests;

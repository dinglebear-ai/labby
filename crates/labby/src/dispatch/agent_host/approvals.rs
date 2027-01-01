//! The `agent_host.approvals.*` actions: what a person has allowed Claude for
//! good, in every app that shows their chats.
//!
//! `labby_agent_host::approvals` keeps the lists and decides what may be in
//! them. That only a person who signed in changes one is checked where the call
//! comes in, since this side does not see how its caller signed in.

use labby_agent_host::approvals::{Approvals, Folder, NewRule, Rule};
use serde::Serialize;
use serde_json::{Value, json};

use super::{AgentHostDispatchContext, SERVICE, host_failed, tool_error, unknown_action};
use crate::dispatch::error::ToolError;
use crate::dispatch::helpers::{optional_bool, optional_str, to_json};

/// What every action here starts with.
pub const PREFIX: &str = "agent_host.approvals.";

/// Whether `action` changes what agents may do unasked, and so needs a person
/// who signed in, or this Labby's own token.
///
/// To follow another Labby's settings is such a change: its rules come along.
#[must_use]
pub fn changes(action: &str, params: &Value) -> bool {
    match action {
        "agent_host.relay.follow_settings" => true,
        "agent_host.relay.join" => {
            !matches!(params["follow_settings"], Value::Null | Value::Bool(false))
        }
        _ => action
            .strip_prefix(PREFIX)
            .is_some_and(|action| action != "list"),
    }
}

/// The installation's rules and trusted folders.
pub fn installation_approvals() -> Result<Approvals, ToolError> {
    let paths = crate::installation::InstallationPaths::resolve().map_err(host_failed)?;
    Ok(at(paths.root()))
}

/// Those of a Labby whose folder is `root`.
pub(super) fn at(root: &std::path::Path) -> Approvals {
    let file = root.join("agent-host").join("approvals.sqlite3");
    Approvals::new(file, root.to_owned())
}

#[derive(Serialize)]
struct ShownRule {
    #[serde(flatten)]
    rule: Rule,
    /// It covers only that very command.
    exact: bool,
}

#[derive(Serialize)]
struct Shown {
    rules: Vec<ShownRule>,
    folders: Vec<Folder>,
    /// The agents whose questions rules answer.
    agents: &'static [&'static str],
    /// The Labby whose rules are used here too, by name.
    #[serde(skip_serializing_if = "Option::is_none")]
    from: Option<String>,
}

enum Which<'a> {
    Rule(&'a str),
    Folder(&'a str),
}

fn which(params: &Value) -> Result<Which<'_>, ToolError> {
    match (optional_str(params, "id")?, optional_str(params, "folder")?) {
        (Some(id), None) => Ok(Which::Rule(id)),
        (None, Some(path)) => Ok(Which::Folder(path)),
        _ => Err(ToolError::InvalidParam {
            message: "name either a rule's `id` or a trusted `folder`".into(),
            param: "id".into(),
        }),
    }
}

pub(super) async fn dispatch(
    context: &AgentHostDispatchContext,
    action: &str,
    params: &Value,
) -> Result<Value, ToolError> {
    let approvals = context.approvals.clone()?;
    let owner = &context.owner;
    let what = action.strip_prefix(PREFIX).unwrap_or_default();
    let done = match what {
        "list" => return list(context, &approvals).await,
        "add" => match (
            optional_str(params, "tool")?,
            optional_str(params, "folder")?,
        ) {
            (Some(tool), None) => {
                let new = NewRule {
                    tool: tool.to_owned(),
                    matches: optional_str(params, "match")?
                        .unwrap_or_default()
                        .to_owned(),
                    agent: optional_str(params, "agent")?.map(str::to_owned),
                    made_in: optional_str(params, "made_in")?.map(str::to_owned),
                };
                to_json(approvals.add_rule(owner, new).await.map_err(tool_error)?)?
            }
            (None, Some(path)) => to_json(
                approvals
                    .add_folder(owner, path)
                    .await
                    .map_err(tool_error)?,
            )?,
            _ => {
                return Err(ToolError::InvalidParam {
                    message: "give either the `tool` a rule allows or a `folder` to trust".into(),
                    param: "tool".into(),
                });
            }
        },
        "set" => {
            let on = optional_bool(params, "on")?.ok_or_else(|| ToolError::MissingParam {
                message: "missing required parameter `on`".into(),
                param: "on".into(),
            })?;
            match which(params)? {
                Which::Rule(id) => approvals.set_rule(owner, id, on).await,
                Which::Folder(path) => approvals.set_folder(owner, path, on).await,
            }
            .map_err(tool_error)?;
            json!({"on": on})
        }
        "remove" => {
            match which(params)? {
                Which::Rule(id) => approvals.remove_rule(owner, id).await,
                Which::Folder(path) => approvals.remove_folder(owner, path).await,
            }
            .map_err(tool_error)?;
            json!({"removed": true})
        }
        "import" => {
            let made_in = optional_str(params, "made_in")?.map(str::to_owned);
            let given = json!({"rules": params["rules"], "folders": params["folders"]});
            let done = approvals.import(owner, given, made_in).await;
            to_json(done.map_err(tool_error)?)?
        }
        _ => return Err(unknown_action(action)),
    };
    // No rule or path: a command can say what somebody works on.
    tracing::info!(
        service = SERVICE,
        event = "approvals.changed",
        change = what,
        "what agents may do unasked was changed"
    );
    if let Some(relay) = &context.relay {
        relay.rules_changed();
    }
    Ok(done)
}

async fn list(
    context: &AgentHostDispatchContext,
    approvals: &Approvals,
) -> Result<Value, ToolError> {
    let owner = &context.owner;
    let list = approvals.list(owner).await.map_err(tool_error)?;
    let followed = list.rules.iter().any(|rule| rule.followed);
    let from = context
        .accounts
        .settings_from()
        .await
        .map_err(tool_error)?
        .filter(|(follower, _)| followed && follower == owner)
        .map(|(_, labby)| labby);
    to_json(Shown {
        rules: (list.rules.into_iter())
            .map(|rule| ShownRule {
                exact: rule.is_exact(),
                rule,
            })
            .collect(),
        folders: list.folders,
        agents: &["claude"],
        from,
    })
}

#[cfg(test)]
mod tests;

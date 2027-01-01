use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::a2ui::catalogs::{Catalog, Catalogs, FOLDER, Unusable};
use crate::a2ui::check::{Report, check};
use crate::dispatch::error::ToolError;
use crate::dispatch::helpers::{action_schema, help_payload, require_str, to_json};

use super::catalog::ACTIONS;

/// The action whose result carries a surface.
pub(crate) const SHOW: &str = "a2ui.show";
/// Problems that the error of a refused surface names.
const PROBLEMS_IN_ERROR: usize = 5;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CatalogParams {
    catalog: String,
    #[serde(default)]
    components: Vec<String>,
    #[serde(default)]
    functions: Vec<String>,
    #[serde(default)]
    whole: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CheckParams {
    messages: Value,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ShowParams {
    messages: Value,
    text: String,
}

#[derive(Serialize)]
struct Listed<'a> {
    id: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    title: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    description: Option<&'a str>,
    /// The file in `folder`; none for an official catalog.
    #[serde(skip_serializing_if = "Option::is_none")]
    file: Option<&'a str>,
    components: usize,
    functions: usize,
}

#[derive(Serialize)]
struct CatalogList<'a> {
    /// Where an app puts its own catalog.
    folder: &'static str,
    catalogs: Vec<Listed<'a>>,
    #[serde(skip_serializing_if = "<[_]>::is_empty")]
    unusable: &'a [Unusable],
}

fn parse<T: serde::de::DeserializeOwned>(params: Value) -> Result<T, ToolError> {
    serde_json::from_value(params).map_err(|error| ToolError::InvalidParam {
        message: error.to_string(),
        param: "params".to_owned(),
    })
}

/// The messages as a list, also when they come as text, as a file does that Code
/// Mode hands over.
fn messages(given: Value) -> Result<Vec<Value>, ToolError> {
    let refused = |message: String| ToolError::InvalidParam {
        message,
        param: "messages".to_owned(),
    };
    let given = match given {
        Value::String(text) => serde_json::from_str(&text)
            .map_err(|error| refused(format!("`messages` is not JSON: {error}")))?,
        given => given,
    };
    match given {
        Value::Array(messages) => Ok(messages),
        _ => Err(refused("`messages` must be a list".to_owned())),
    }
}

fn list(catalogs: &Catalogs) -> Result<Value, ToolError> {
    to_json(CatalogList {
        folder: FOLDER,
        catalogs: catalogs
            .list
            .iter()
            .map(|catalog| Listed {
                id: &catalog.id,
                title: catalog.text("title"),
                description: catalog.text("description"),
                file: catalog.file.as_deref(),
                components: catalog.names("components").count(),
                functions: catalog.names("functions").count(),
            })
            .collect(),
        unusable: &catalogs.unusable,
    })
}

fn read(params: &CatalogParams, catalogs: &Catalogs) -> Result<Value, ToolError> {
    let catalog = catalogs
        .get(&params.catalog)
        .ok_or_else(|| ToolError::InvalidParam {
            message: format!(
                "there is no catalog `{}`; there are `{}`",
                params.catalog,
                catalogs.ids().join("`, `")
            ),
            param: "catalog".to_owned(),
        })?;
    if params.whole {
        return Ok(catalog.document.clone());
    }
    if params.components.is_empty() && params.functions.is_empty() {
        let summary = |section: &str| -> BTreeMap<&str, &str> {
            catalog
                .names(section)
                .map(|name| {
                    let about = catalog
                        .definition(section, name)
                        .and_then(|definition| definition.get("description")?.as_str());
                    (name, about.unwrap_or_default())
                })
                .collect()
        };
        return Ok(json!({
            "id": catalog.id,
            "title": catalog.text("title"),
            "description": catalog.text("description"),
            "instructions": catalog.text("instructions"),
            "components": summary("components"),
            "functions": summary("functions"),
        }));
    }
    let mut definitions = BTreeMap::new();
    let components = pick(catalog, "components", &params.components, &mut definitions)?;
    let functions = pick(catalog, "functions", &params.functions, &mut definitions)?;
    Ok(json!({
        "id": catalog.id,
        "components": components,
        "functions": functions,
        "$defs": definitions,
    }))
}

/// The definitions of `names`, and in `definitions` what they refer to.
fn pick<'a>(
    catalog: &'a Catalog,
    section: &str,
    names: &[String],
    definitions: &mut BTreeMap<String, &'a Value>,
) -> Result<Map<String, Value>, ToolError> {
    let mut picked = Map::new();
    for name in names {
        let definition =
            catalog
                .definition(section, name)
                .ok_or_else(|| ToolError::InvalidParam {
                    message: format!("`{}` has no `{name}` in `{section}`", catalog.id),
                    param: section.to_owned(),
                })?;
        picked.insert(name.clone(), definition.clone());
        let mut open = vec![definition];
        while let Some(schema) = open.pop() {
            match schema {
                Value::Object(entries) => {
                    let target = entries
                        .get("$ref")
                        .and_then(Value::as_str)
                        .and_then(|reference| reference.split_once("#/$defs/"))
                        .filter(|(file, _)| file.is_empty() || file.ends_with("catalog.json"))
                        .and_then(|(_, name)| {
                            let name = name.split('/').next()?;
                            Some((name, catalog.definition("$defs", name)?))
                        });
                    if let Some((name, target)) = target
                        && definitions.insert(name.to_owned(), target).is_none()
                    {
                        open.push(target);
                    }
                    open.extend(entries.values());
                }
                Value::Array(entries) => open.extend(entries),
                _ => {}
            }
        }
    }
    Ok(picked)
}

/// Check what is to be shown. Its messages stay in the answer, where an MCP
/// client gets them from [`take_surface`] and any other reads them itself.
fn show(params: ShowParams, catalogs: &Catalogs) -> Result<Value, ToolError> {
    if params.text.trim().is_empty() {
        return Err(ToolError::InvalidParam {
            message: "`text` says what the surface shows, for a client that does not draw it"
                .to_owned(),
            param: "text".to_owned(),
        });
    }
    let messages = messages(params.messages)?;
    let report = check(&messages, catalogs);
    if !report.ok {
        return Err(refusal(&report));
    }
    for (index, message) in messages.iter().enumerate() {
        if let Some(what) = unanswered(message) {
            return Err(ToolError::InvalidParam {
                message: format!(
                    "message {index} {what}, and Labby answers nothing that a surface sends. Use a function of the client, such as `openUrl`, instead"
                ),
                param: "messages".to_owned(),
            });
        }
    }
    if report.surfaces.is_empty() {
        return Err(ToolError::InvalidParam {
            message: "the messages leave no surface to show".to_owned(),
            param: "messages".to_owned(),
        });
    }
    Ok(json!({
        "text": params.text,
        "surfaces": report.surfaces,
        "catalogs": report.catalogs,
        "notes": report.notes,
        "messages": messages,
    }))
}

/// What in `value` waits for an answer from the server that shows it. A client
/// would send that to Labby, which could only pass it to some other server.
fn unanswered(value: &Value) -> Option<&'static str> {
    match value {
        Value::Array(entries) => entries.iter().find_map(unanswered),
        Value::Object(entries) => {
            if entries.contains_key("callRendererFunction")
                || entries.contains_key("agentFunctionResponse")
            {
                Some("is a function call")
            } else if entries.get("sendDataModel") == Some(&Value::Bool(true)) {
                Some("has `sendDataModel`")
            } else if entries
                .get("event")
                .is_some_and(|event| event.get("name").is_some())
            {
                Some("has a component that sends an event")
            } else {
                // Data may look like anything.
                entries
                    .iter()
                    .filter(|(key, _)| !matches!(key.as_str(), "dataModel" | "updateDataModel"))
                    .find_map(|(_, entry)| unanswered(entry))
            }
        }
        _ => None,
    }
}

fn refusal(report: &Report) -> ToolError {
    let mut lines: Vec<_> = report
        .problems
        .iter()
        .take(PROBLEMS_IN_ERROR)
        .map(|found| match &found.component {
            Some(component) => format!("{} (`{component}`): {}", found.at, found.what),
            None => format!("{}: {}", found.at, found.what),
        })
        .collect();
    if report.problems.len() > PROBLEMS_IN_ERROR || report.more {
        lines.push("`a2ui.check` lists the others".to_owned());
    }
    ToolError::InvalidParam {
        message: format!("the surface has problems. {}", lines.join(". ")),
        param: "messages".to_owned(),
    }
}

/// Take the messages out of the answer to [`SHOW`], with the catalogs that they
/// need.
pub(crate) fn take_surface(shown: &mut Value) -> Option<(Vec<Value>, BTreeSet<String>)> {
    let Value::Array(messages) = shown.as_object_mut()?.remove("messages")? else {
        return None;
    };
    let catalogs = serde_json::from_value(shown.get("catalogs")?.clone()).ok()?;
    Some((messages, catalogs))
}

pub async fn dispatch(action: &str, params: Value) -> Result<Value, ToolError> {
    match action {
        "help" => Ok(help_payload("a2ui", ACTIONS)),
        "schema" => {
            let action = require_str(&params, "action")?;
            action_schema(ACTIONS, action)
        }
        "a2ui.catalogs" => list(&*Catalogs::load().await),
        "a2ui.catalog" => read(&parse(params)?, &*Catalogs::load().await),
        "a2ui.check" => {
            let messages = messages(parse::<CheckParams>(params)?.messages)?;
            to_json(run(move |catalogs| check(&messages, catalogs)).await?)
        }
        SHOW => {
            let params = parse(params)?;
            run(move |catalogs| show(params, catalogs)).await?
        }
        unknown => Err(ToolError::UnknownAction {
            message: format!("unknown action `{unknown}` for service `a2ui`"),
            valid: ACTIONS
                .iter()
                .map(|action| action.name.to_string())
                .collect(),
            hint: None,
        }),
    }
}

/// Run a check off the async threads: a large surface, or the first use of a
/// large catalog, takes a while.
async fn run<T: Send + 'static>(
    check: impl FnOnce(&Catalogs) -> T + Send + 'static,
) -> Result<T, ToolError> {
    let catalogs = Catalogs::load().await;
    tokio::task::spawn_blocking(move || check(&catalogs))
        .await
        .map_err(|error| ToolError::internal_message(format!("the check stopped: {error}")))
}

#[cfg(test)]
#[path = "dispatch_tests.rs"]
mod tests;

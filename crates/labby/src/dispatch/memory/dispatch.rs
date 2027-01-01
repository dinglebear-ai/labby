use labby_primitives::access::{Capability, OwnerScope, PrincipalId, ResourceFamily};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::access::{AccessRuntime, AuthorityCeiling, FileStashOwnerAuthorization};
use crate::dispatch::error::ToolError;
use crate::dispatch::helpers::{
    action_schema, help_payload, require_known_action, require_str, to_json,
};
use crate::memory::{Fact, Limits, Memory, MemoryError};

use super::catalog::ACTIONS;

const SERVICE: &str = "memory";
/// How many facts one import takes. A longer list goes in several.
const MAX_IMPORT: usize = 500;

/// Who asks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Caller {
    /// The person, in the web page or an app they signed in to.
    Person,
    /// An agent that works for the person, over MCP.
    Agent,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Save {
    text: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Search {
    query: String,
    limit: Option<usize>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Recall {
    message: String,
    about: Option<String>,
    max_facts: Option<usize>,
    max_chars: Option<usize>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct List {
    before: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Edit {
    id: String,
    text: String,
    previous_text: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Forget {
    id: String,
    previous_text: String,
    /// Clients of several surfaces send it. Each surface asks in its own way
    /// before it gets here.
    #[serde(default, rename = "confirm")]
    _confirm: serde::de::IgnoredAny,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Import {
    facts: Vec<Imported>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Imported {
    text: String,
    at: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Turn {
    on: Option<bool>,
}

#[derive(Serialize)]
struct Saved {
    /// `false` when the fact was there already.
    saved: bool,
    fact: Fact,
}

#[derive(Serialize)]
struct Found {
    facts: Vec<Fact>,
}

#[derive(Serialize)]
struct Edited {
    fact: Fact,
}

#[derive(Serialize)]
struct Forgotten {
    forgotten: bool,
}

#[derive(Serialize)]
struct Refused {
    /// Its place in the list that was sent, from 0.
    index: usize,
    reason: String,
}

#[derive(Serialize)]
struct Done {
    saved: usize,
    already_there: usize,
    refused: Vec<Refused>,
}

fn sdk(kind: &str, message: impl Into<String>) -> ToolError {
    ToolError::Sdk {
        sdk_kind: kind.to_owned(),
        message: message.into(),
    }
}

fn invalid(param: &str, message: impl Into<String>) -> ToolError {
    ToolError::InvalidParam {
        param: param.to_owned(),
        message: message.into(),
    }
}

impl From<MemoryError> for ToolError {
    fn from(error: MemoryError) -> Self {
        let message = error.to_string();
        match error {
            MemoryError::Length | MemoryError::Secret => invalid("text", message),
            MemoryError::Gone => sdk("not_found", message),
            MemoryError::Off | MemoryError::Changed | MemoryError::Duplicate => {
                sdk("conflict", message)
            }
            MemoryError::Full => sdk("quota_exceeded", message),
            MemoryError::Store(_) => sdk("service_unavailable", message),
        }
    }
}

fn read<T: for<'de> Deserialize<'de>>(params: Value) -> Result<T, ToolError> {
    // A call may leave out `params`.
    let params = if params.is_null() {
        Value::Object(serde_json::Map::new())
    } else {
        params
    };
    serde_json::from_value(params).map_err(|error| {
        let message = error.to_string();
        let param = message.split('`').nth(1).unwrap_or("params").to_owned();
        if message.starts_with("missing field") {
            ToolError::MissingParam { message, param }
        } else if message.starts_with("unknown field") {
            invalid(&param, message)
        } else {
            // Here serde quotes what was sent, which may be a secret.
            invalid("params", "a parameter has the wrong type")
        }
    })
}

fn number(
    name: &str,
    value: Option<usize>,
    default: usize,
    most: usize,
) -> Result<usize, ToolError> {
    match value {
        None => Ok(default),
        Some(value) if (1..=most).contains(&value) => Ok(value),
        Some(_) => Err(invalid(name, format!("`{name}` is 1 to {most}"))),
    }
}

fn fact_id(name: &str, value: &str) -> Result<i64, ToolError> {
    value
        .parse()
        .ok()
        .filter(|id| *id > 0)
        .ok_or_else(|| invalid(name, format!("`{name}` is not one that memory gave out")))
}

fn forbidden(message: &str) -> ToolError {
    ToolError::Forbidden {
        message: message.to_owned(),
        required_scopes: Vec::new(),
    }
}

/// What the registry can answer without knowing who asks.
pub async fn dispatch(action: &str, params: Value) -> Result<Value, ToolError> {
    match action {
        "help" => Ok(help_payload(SERVICE, ACTIONS)),
        "schema" => action_schema(ACTIONS, require_str(&params, "action")?),
        _ => {
            require_known_action(SERVICE, ACTIONS, action)?;
            Err(forbidden("memory needs a verified person"))
        }
    }
}

/// What a caller needs for `action` on their own memory. To turn memory on or
/// off takes [`Capability::ScopeManage`].
pub(crate) fn required_capability(action: &str) -> Option<Capability> {
    Some(match action {
        "memory.search" | "memory.recall" | "memory.list" | "memory.settings" => {
            Capability::ScopeRead
        }
        "memory.save" | "memory.import" => Capability::ScopeCreate,
        "memory.edit" => Capability::ScopeManage,
        "memory.forget" => Capability::ScopeDelete,
        _ => return None,
    })
}

/// Check that the caller may take `action` on their own memory, and say whose
/// memory that is. There is no way to name another person's.
pub(crate) async fn authorize(
    runtime: &AccessRuntime,
    identity: labby_auth::VerifiedIdentity,
    ceiling: AuthorityCeiling,
    action: &str,
    params: &Value,
) -> Result<FileStashOwnerAuthorization, ToolError> {
    let needed = required_capability(action).ok_or_else(|| {
        require_known_action(SERVICE, ACTIONS, action)
            .err()
            .unwrap_or_else(|| invalid("action", "the action takes no person"))
    })?;
    let turns = action == "memory.settings" && params.get("on").is_some_and(|on| !on.is_null());
    let capability = if turns {
        Capability::ScopeManage
    } else {
        needed
    };
    let principal = runtime
        .resolve_file_stash_principal(identity.clone())
        .await
        .map_err(denied)?;
    let owner = OwnerScope::Personal(
        PrincipalId::new(principal.as_str()).map_err(|_| sdk("not_found", NO_MEMORY))?,
    );
    let now = u64::try_from(jiff::Timestamp::now().as_millisecond())
        .map_err(|_| sdk("service_unavailable", "the clock of this machine is wrong"))?;
    let authorization = runtime
        .authorize_owner(
            SERVICE,
            ResourceFamily::Memory,
            identity,
            ceiling,
            owner,
            action,
            capability,
            now,
        )
        .await
        .map_err(denied)?;
    authorization
        .validate_before_commit()
        .await
        .map_err(denied)?;
    Ok(authorization)
}

const NO_MEMORY: &str = "there is no memory for this caller";

fn denied(error: crate::access::FileStashPrincipalResolutionError) -> ToolError {
    use crate::access::FileStashPrincipalResolutionError as E;
    match error {
        E::Runtime(error) => crate::dispatch::access_errors::map_runtime_error(SERVICE, error),
        E::IdentityUnavailable => sdk("not_found", NO_MEMORY),
        E::StoreUnavailable => sdk("service_unavailable", "Labby could not check who asks"),
    }
}

/// Run `action` on the memory of `owner`, who [`authorize`] found.
pub(crate) async fn dispatch_for_owner(
    memory: &Memory,
    owner: &str,
    caller: Caller,
    action: &str,
    params: Value,
) -> Result<Value, ToolError> {
    match action {
        "memory.save" => {
            let params: Save = read(params)?;
            let (fact, saved) = memory.save(owner, params.text).await?;
            to_json(Saved { saved, fact })
        }
        "memory.search" => {
            let params: Search = read(params)?;
            if params.query.trim().is_empty() {
                return Err(invalid("query", "`query` is empty"));
            }
            let limit = number("limit", params.limit, 5, 10)?;
            let facts = memory.search(owner, params.query, limit).await?;
            to_json(Found { facts })
        }
        "memory.recall" => {
            let params: Recall = read(params)?;
            let usual = Limits::default();
            let limits = Limits {
                facts: number("max_facts", params.max_facts, usual.facts, 10)?,
                chars: number("max_chars", params.max_chars, usual.chars, 4000)?,
            };
            to_json(
                memory
                    .recall(owner, params.message, params.about, limits)
                    .await?,
            )
        }
        "memory.list" => {
            let params: List = read(params)?;
            let before = params
                .before
                .map(|before| fact_id("before", &before))
                .transpose()?;
            to_json(memory.list(owner, before).await?)
        }
        "memory.edit" => {
            let params: Edit = read(params)?;
            let id = fact_id("id", &params.id)?;
            let fact = memory
                .edit(owner, id, params.previous_text, params.text)
                .await?;
            to_json(Edited { fact })
        }
        "memory.forget" => {
            let params: Forget = read(params)?;
            let id = fact_id("id", &params.id)?;
            let forgotten = memory.forget(owner, id, params.previous_text).await?;
            to_json(Forgotten { forgotten })
        }
        "memory.import" => {
            if caller == Caller::Agent {
                return Err(forbidden("only a person can import facts into memory"));
            }
            import(memory, owner, read(params)?).await
        }
        "memory.settings" => {
            let params: Turn = read(params)?;
            if caller == Caller::Agent && params.on.is_some() {
                return Err(forbidden("only a person can turn memory on or off"));
            }
            to_json(memory.settings(owner, params.on).await?)
        }
        _ => dispatch(action, params).await,
    }
}

async fn import(memory: &Memory, owner: &str, params: Import) -> Result<Value, ToolError> {
    if params.facts.len() > MAX_IMPORT {
        return Err(invalid(
            "facts",
            format!("`facts` has more than {MAX_IMPORT}; import them in several lists"),
        ));
    }
    let facts = params
        .facts
        .into_iter()
        .enumerate()
        .map(|(index, fact)| {
            let at = fact
                .at
                .map(|at| {
                    at.parse::<jiff::Timestamp>().map_err(|_| {
                        invalid(
                            "facts",
                            format!("`facts[{index}].at` is not an RFC 3339 time"),
                        )
                    })
                })
                .transpose()?;
            Ok((fact.text, at))
        })
        .collect::<Result<Vec<_>, ToolError>>()?;
    let mut done = Done {
        saved: 0,
        already_there: 0,
        refused: Vec::new(),
    };
    for (index, kept) in memory.save_all(owner, facts).await?.into_iter().enumerate() {
        match kept {
            Ok((_, true)) => done.saved += 1,
            Ok((_, false)) => done.already_there += 1,
            Err(error) => done.refused.push(Refused {
                index,
                reason: error.to_string(),
            }),
        }
    }
    to_json(done)
}

#[cfg(test)]
#[path = "dispatch_tests.rs"]
mod tests;

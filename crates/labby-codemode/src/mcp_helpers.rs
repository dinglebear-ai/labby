//! Validated arguments for the MCP helpers a script calls by name: resource
//! templates, suggested values (completion) and events.
//!
//! The sandbox sends untrusted JSON. This module turns it into typed queries
//! and hands them to the [`CodeModeHost`], which owns routing and access.

use std::collections::HashMap;
use std::time::Duration;

use labby_runtime::error::ToolError;
use serde_json::{Map, Value};
use tokio::time::Instant;

use crate::execute::MAX_CAPABILITY_IDENTIFIER_BYTES;
use crate::host::CodeModeHost;
use crate::types::{CodeModeCaller, CodeModeSurface, ToolScope};

/// Longest wait one `codemode.pollEvents` may ask for: the longest run.
const MAX_EVENT_WAIT: Duration = Duration::from_mins(5);

/// What a wait leaves of the run, so that the script can use its answer.
const RUN_RESERVE: Duration = Duration::from_secs(5);

/// Shorten the wait of a `pollEvents` call ID to fit the REMAINING time of its
/// run. A wait that outlives the run would lose the cursor it reached. `false`
/// says that there is no time left to wait at all.
#[must_use]
pub(crate) fn fit_wait(id: &str, params: &mut Value, remaining: Duration) -> bool {
    if id != "__lab_internal::poll_events" {
        return true;
    }
    let most = remaining.saturating_sub(RUN_RESERVE);
    let most = u64::try_from(most.as_millis()).unwrap_or(u64::MAX);
    if let Some(wait) = params.get_mut("waitMs")
        && wait.as_u64().is_some_and(|wait| wait > most)
    {
        *wait = Value::from(most);
        return most > 0;
    }
    true
}

/// One request for suggested values (`completion/complete`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompletionQuery {
    /// A listed `uriTemplate`, or a prompt as `getPrompt` takes it.
    pub target: String,
    /// The template variable or prompt argument to suggest values for.
    pub argument: String,
    /// What has been typed so far.
    pub value: String,
    /// Arguments that already have a value.
    pub arguments: HashMap<String, String>,
}

/// One read of an event's occurrences.
#[derive(Debug, Clone, PartialEq)]
pub struct EventPoll {
    /// `<upstream>/<event>`, or the name of one of Labby's own events.
    pub name: String,
    /// The other `events/poll` fields, as MCP spells them.
    pub params: Map<String, Value>,
    /// When to stop waiting for a first event. `None` reads once. It is a
    /// point in time so that connecting the upstream counts as waiting.
    pub wait_until: Option<Instant>,
}

fn invalid(param: &str, message: impl Into<String>) -> ToolError {
    ToolError::InvalidParam {
        message: message.into(),
        param: param.to_owned(),
    }
}

fn bounded<'a>(params: &'a Value, param: &str) -> Result<&'a str, ToolError> {
    let text = params
        .get(param)
        .and_then(Value::as_str)
        .filter(|text| !text.trim().is_empty())
        .ok_or_else(|| ToolError::MissingParam {
            message: format!("`{param}` must be a non-empty string"),
            param: param.to_owned(),
        })?;
    check_length(param, text)?;
    Ok(text)
}

fn check_length(param: &str, text: &str) -> Result<(), ToolError> {
    if text.len() > MAX_CAPABILITY_IDENTIFIER_BYTES {
        return Err(invalid(
            param,
            format!("`{param}` exceeds {MAX_CAPABILITY_IDENTIFIER_BYTES} bytes"),
        ));
    }
    Ok(())
}

fn object<'a>(params: &'a Value, param: &str) -> Result<Option<&'a Map<String, Value>>, ToolError> {
    match params.get(param) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Object(fields)) => Ok(Some(fields)),
        Some(_) => Err(invalid(param, format!("`{param}` must be an object"))),
    }
}

impl CompletionQuery {
    fn parse(params: &Value) -> Result<Self, ToolError> {
        let value = match params.get("value") {
            None | Some(Value::Null) => String::new(),
            Some(Value::String(value)) => value.clone(),
            Some(_) => return Err(invalid("value", "`value` must be a string")),
        };
        check_length("value", &value)?;
        let mut arguments = HashMap::new();
        let mut bytes = 0usize;
        for (name, given) in object(params, "arguments")?.into_iter().flatten() {
            let Value::String(given) = given else {
                return Err(invalid(
                    "arguments",
                    format!("argument `{name}` must be a string"),
                ));
            };
            bytes = bytes.saturating_add(name.len()).saturating_add(given.len());
            arguments.insert(name.clone(), given.clone());
        }
        if bytes > MAX_CAPABILITY_IDENTIFIER_BYTES {
            return Err(invalid(
                "arguments",
                format!("`arguments` exceed {MAX_CAPABILITY_IDENTIFIER_BYTES} bytes together"),
            ));
        }
        Ok(Self {
            target: bounded(params, "target")?.to_owned(),
            argument: bounded(params, "argument")?.to_owned(),
            value,
            arguments,
        })
    }
}

impl EventPoll {
    fn parse(params: &Value) -> Result<Self, ToolError> {
        let name = bounded(params, "name")?.to_owned();
        let mut fields = Map::new();
        if let Some(arguments) = object(params, "arguments")? {
            fields.insert("arguments".to_owned(), Value::Object(arguments.clone()));
        }
        match params.get("cursor") {
            None | Some(Value::Null) => {}
            Some(Value::String(cursor)) => {
                check_length("cursor", cursor)?;
                fields.insert("cursor".to_owned(), Value::String(cursor.clone()));
            }
            Some(_) => return Err(invalid("cursor", "`cursor` must be a string or null")),
        }
        for param in ["maxEvents", "maxAgeMs"] {
            if let Some(count) = whole_number(params, param)? {
                fields.insert(param.to_owned(), Value::from(count));
            }
        }
        let wait_until = whole_number(params, "waitMs")?
            .filter(|wait| *wait > 0)
            .map(|wait| Instant::now() + Duration::from_millis(wait).min(MAX_EVENT_WAIT));
        Ok(Self {
            name,
            params: fields,
            wait_until,
        })
    }
}

fn whole_number(params: &Value, param: &str) -> Result<Option<u64>, ToolError> {
    match params.get(param) {
        None | Some(Value::Null) => Ok(None),
        Some(value) => value
            .as_u64()
            .map(Some)
            .ok_or_else(|| invalid(param, format!("`{param}` must be a whole number"))),
    }
}

/// Dispatch one of this module's internal calls.
pub(crate) async fn dispatch<H: CodeModeHost>(
    host: &H,
    tool: &str,
    params: &Value,
    caller: &CodeModeCaller,
    surface: CodeModeSurface,
    scope: &ToolScope,
) -> Result<Value, ToolError> {
    match tool {
        "list_resource_templates" => {
            let upstream = bounded(params, "upstream")?.to_owned();
            host.list_resource_templates(upstream, caller, surface, scope)
                .await
        }
        "complete" => {
            let query = CompletionQuery::parse(params)?;
            host.complete(query, caller, surface, scope).await
        }
        "list_events" => {
            let upstream = match params.get("upstream") {
                None | Some(Value::Null) => None,
                Some(_) => Some(bounded(params, "upstream")?.to_owned()),
            };
            host.list_events(upstream, caller, surface, scope).await
        }
        _ => {
            let poll = EventPoll::parse(params)?;
            host.poll_events(poll, caller, surface, scope).await
        }
    }
}

#[cfg(test)]
#[path = "mcp_helpers_tests.rs"]
mod tests;

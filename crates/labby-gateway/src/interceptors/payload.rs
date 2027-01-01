//! What a changed payload must still be.
//!
//! A payload is the request's params (`{name, arguments}` or `{uri}`) or the
//! result object, as the draft's SDKs send it. The draft's prose wraps requests
//! in `{method, params}`, but `event` already says the method.

use labby_runtime::mcp_extensions::interceptors::InterceptorPhase;
use rmcp::model::{CallToolResult, GetPromptResult, ReadResourceResult};
use serde::de::DeserializeOwned;
use serde_json::Value;

use super::wire::{EVENT_PROMPTS_GET, EVENT_RESOURCES_READ, EVENT_TOOLS_CALL};

/// Labels a server puts on its data. They stay as the server sent them, so an
/// interceptor cannot take one off.
const DATA_LABELS_META_KEY: &str = "io.modelcontextprotocol/data-labels";

/// Hold CHANGED, made from BEFORE, to the shape of EVENT and PHASE. What is
/// called or read must stay the same: everything Labby allowed was allowed for
/// that.
pub(super) fn check_change(
    event: &str,
    phase: InterceptorPhase,
    before: &Value,
    mut changed: Value,
) -> Result<Value, String> {
    if phase == InterceptorPhase::Response {
        keep_data_labels(before, &mut changed)?;
        match event {
            EVENT_TOOLS_CALL => parses::<CallToolResult>(&changed)?,
            EVENT_PROMPTS_GET => parses::<GetPromptResult>(&changed)?,
            EVENT_RESOURCES_READ => parses::<ReadResourceResult>(&changed)?,
            _ => {}
        }
        return Ok(changed);
    }
    let (fixed, free) = if event == EVENT_RESOURCES_READ {
        ("uri", None)
    } else {
        ("name", Some("arguments"))
    };
    let Some(fields) = changed.as_object() else {
        return Err("the changed payload is not an object".to_owned());
    };
    if fields.get(fixed) != before.get(fixed) {
        return Err(format!("an interceptor may not change `{fixed}`"));
    }
    if let Some(key) = fields
        .keys()
        .find(|key| *key != fixed && Some(key.as_str()) != free)
    {
        return Err(format!("an interceptor may not add `{key}`"));
    }
    if let Some(arguments) = free.and_then(|free| fields.get(free)) {
        let Some(arguments) = arguments.as_object() else {
            return Err("the changed arguments are not an object".to_owned());
        };
        if event == EVENT_PROMPTS_GET && !arguments.values().all(Value::is_string) {
            return Err("prompt arguments must stay strings".to_owned());
        }
    }
    Ok(changed)
}

fn parses<T: DeserializeOwned>(changed: &Value) -> Result<(), String> {
    // The parser's own words can quote the result.
    serde_json::from_value::<T>(changed.clone())
        .map(drop)
        .map_err(|_| "the changed result is not valid for its method".to_owned())
}

fn keep_data_labels(before: &Value, changed: &mut Value) -> Result<(), String> {
    let Some(labels) = before
        .get("_meta")
        .and_then(|meta| meta.get(DATA_LABELS_META_KEY))
    else {
        return Ok(());
    };
    let Some(result) = changed.as_object_mut() else {
        return Err("the changed result is not an object".to_owned());
    };
    let meta = result
        .entry("_meta")
        .or_insert_with(|| Value::Object(serde_json::Map::new()));
    if meta.is_null() {
        *meta = Value::Object(serde_json::Map::new());
    }
    let Some(meta) = meta.as_object_mut() else {
        return Err("the changed `_meta` is not an object".to_owned());
    };
    meta.insert(DATA_LABELS_META_KEY.to_owned(), labels.clone());
    Ok(())
}

//! Tool and data labels where Labby is the MCP server: on its own tools and
//! answers, on the tools it lists for connected servers, and on the answer of a
//! Code Mode run. `labby_gateway::labels` holds the rules.
//!
//! Every function here changes nothing while `[mcp.extensions.labels]` is off.
//! Labels go in `_meta` only: the specification keeps them out of content and
//! `structuredContent`, so a model sees them only if its app shows them.

use labby_codemode::labels::{BASIC_SCHEME, DATA_CLASS_SCHEME, DATA_LABELS_KEY, FIDES_SCHEME};
use labby_gateway::labels::{EFFECT_SCHEME, LABELS_KEY, PRIMITIVE_ANNOTATIONS_KEY};
use labby_runtime::mcp_extensions::{McpExtension, enabled};
use rmcp::model::{CallToolResult, GetTaskResult, JsonObject, MetaObject, TaskPayload, Tool};
use serde_json::{Map, Value, json};

/// What Labby announces: the schemes of its own tools and answers, and those it
/// combines on the answer of a Code Mode run. Labels of
/// other schemes pass through as their server wrote them.
pub(crate) fn capabilities() -> Vec<(&'static str, JsonObject)> {
    let schemes = |schemes: &[&str]| JsonObject::from_iter([("schemes".into(), json!(schemes))]);
    vec![
        (
            DATA_LABELS_KEY,
            schemes(&[BASIC_SCHEME, DATA_CLASS_SCHEME, FIDES_SCHEME]),
        ),
        (PRIMITIVE_ANNOTATIONS_KEY, schemes(&[EFFECT_SCHEME])),
    ]
}

/// Say on one of Labby's own tools what calling it does. A tool with many
/// actions gets the label of its furthest-reaching one.
pub(crate) fn label_own_tool(mut tool: Tool) -> Tool {
    if !enabled(McpExtension::Labels) {
        return tool;
    }
    let hints = tool.annotations.as_ref();
    let effect = if hints.and_then(|hints| hints.read_only_hint) == Some(true) {
        "none"
    } else if hints.and_then(|hints| hints.destructive_hint) == Some(false) {
        "modifies"
    } else {
        "consequential"
    };
    let schemes = json!({ EFFECT_SCHEME: {"effectHint": effect} });
    meta(&mut tool.meta).insert(
        PRIMITIVE_ANNOTATIONS_KEY.to_owned(),
        json!({ "schemes": schemes }),
    );
    tool
}

/// Take an entry made in Labby's name off the META of what a connected server
/// answered.
pub(crate) fn drop_forged_account(meta: &mut Option<MetaObject>) {
    if enabled(McpExtension::Labels)
        && let Some(meta) = meta
    {
        meta.0.remove(LABELS_KEY);
    }
}

/// The same for a task of a connected server, and for the answer in it.
pub(crate) fn drop_forged_task_account(task: &mut GetTaskResult) {
    drop_forged_account(&mut task.meta);
    if enabled(McpExtension::Labels)
        && let TaskPayload::Completed { result } = &mut task.task.payload
        && let Some(meta) = result.get_mut("_meta").and_then(Value::as_object_mut)
    {
        meta.remove(LABELS_KEY);
    }
}

/// Labels for an answer of one of Labby's own services. `None` says only that
/// Labby does not label it, not that it is public.
fn service_labels(service: &str, action: &str) -> Option<Value> {
    if matches!(action, "help" | "schema") {
        return None;
    }
    match service {
        "access" | "artifacts" | "memory" | "stash" => Some(json!({"sensitive": true})),
        // Log lines and messages can also hold text that someone else wrote.
        "server_logs" | "messages" => Some(json!({"sensitive": true, "untrusted": true})),
        // Found on public registries.
        "discover" => Some(json!({"untrusted": true})),
        _ => None,
    }
}

/// Label the answer of one of Labby's own services.
pub(crate) fn label_own_answer(service: &str, action: &str, meta_of: &mut Option<MetaObject>) {
    if enabled(McpExtension::Labels)
        && let Some(labels) = service_labels(service, action)
    {
        let schemes = json!({ BASIC_SCHEME: labels });
        meta(meta_of).insert(DATA_LABELS_KEY.to_owned(), json!({ "schemes": schemes }));
    }
}

/// Label the report of a run that was cut off. The labels of what it touched
/// went with it, so the report asks for all the care that they could have.
#[cfg(feature = "gateway")]
pub(crate) fn label_kept_report(meta_of: &mut Option<MetaObject>) {
    if enabled(McpExtension::Labels) {
        let schemes = json!({ BASIC_SCHEME: {"sensitive": true, "untrusted": true} });
        meta(meta_of).insert(DATA_LABELS_KEY.to_owned(), json!({ "schemes": schemes }));
    }
}

/// Bytes that a run's labels may always take, like the trace beside them, even
/// when the answer already fills its budget. The combined labels stay even when
/// they alone are larger.
const MIN_LABEL_BYTES: usize = 2048;

/// Put the labels of a whole run on its answer. When the answer would then be
/// larger than MAX_BYTES, the last of the list go and count as omitted.
pub(crate) fn label_run(result: &mut CallToolResult, labels: Map<String, Value>, max_bytes: usize) {
    if labels.is_empty() {
        return;
    }
    let size = |result: &CallToolResult| serde_json::to_vec(result).map_or(0, |json| json.len());
    let max_bytes = max_bytes.max(size(result) + MIN_LABEL_BYTES);
    meta(&mut result.meta).extend(labels);
    let mut bytes = size(result);
    let mut dropped = 0_u64;
    while bytes > max_bytes
        && let Some(record) = meta(&mut result.meta)
            .get_mut(LABELS_KEY)
            .and_then(|account| account["labels"].as_array_mut()?.pop())
    {
        if dropped == 0 {
            // `,"omitted":` and its number, added below.
            bytes += 32;
        }
        dropped += 1;
        bytes = bytes.saturating_sub(record.to_string().len() + 1);
    }
    if dropped > 0 {
        let account = &mut meta(&mut result.meta)[LABELS_KEY];
        let before = account["omitted"].as_u64().unwrap_or(0);
        account["omitted"] = json!(before.saturating_add(dropped));
    }
}

/// The label entries of META, to show beside an answer outside MCP.
pub(crate) fn label_entries(meta: Option<&MetaObject>) -> Map<String, Value> {
    [DATA_LABELS_KEY, LABELS_KEY]
        .into_iter()
        .filter_map(|key| Some((key.to_owned(), meta?.0.get(key)?.clone())))
        .collect()
}

fn meta(meta: &mut Option<MetaObject>) -> &mut Map<String, Value> {
    &mut meta.get_or_insert_with(|| MetaObject(Map::new())).0
}

#[cfg(test)]
#[path = "labels_tests.rs"]
mod tests;

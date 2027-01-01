//! Tool and data labels where Labby is the MCP server: on its own tools and
//! answers, on the tools it lists for connected servers, and on the answer of a
//! Code Mode run. `labby_gateway::labels` holds the rules.
//!
//! Every function here changes nothing while `[mcp.extensions.labels]` is off.
//! Labels go in `_meta` only: the specification keeps them out of content and
//! `structuredContent`, so a model sees them only if its app shows them.

use labby_codemode::labels::{BASIC_SCHEME, DATA_LABELS_KEY};
use labby_gateway::labels::{
    EFFECT_SCHEME, LABELS_KEY, LabelRules, PRIMITIVE_ANNOTATIONS_KEY, tool_meta,
};
use labby_runtime::mcp_extensions::{McpExtension, enabled};
use rmcp::model::{CallToolResponse, CallToolResult, JsonObject, MetaObject, Tool};
use serde_json::{Map, Value, json};

/// What Labby announces: the schemes its own tools and answers use. Labels of
/// other schemes pass through as their server wrote them.
pub(crate) fn capabilities() -> Vec<(&'static str, JsonObject)> {
    let schemes = |schemes: &[&str]| JsonObject::from_iter([("schemes".into(), json!(schemes))]);
    vec![
        (DATA_LABELS_KEY, schemes(&[BASIC_SCHEME])),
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

/// Say on a connected server's tool what Labby knows about it and who said so.
/// The server's own labels stay as they are. An entry it made in Labby's name
/// goes, or a claim could pass for one of your settings.
pub(crate) fn label_upstream_tool(upstream: &str, tool: &mut Tool) {
    let Some(rules) = LabelRules::current() else {
        return;
    };
    if let Some(meta) = tool.meta.as_mut() {
        meta.0.remove(LABELS_KEY);
    }
    if let Some(account) = tool_meta(&rules, upstream, tool) {
        meta(&mut tool.meta).insert(LABELS_KEY.to_owned(), account);
    }
}

/// Take an entry made in Labby's name off a connected server's own answer.
pub(crate) fn drop_forged_account(response: &mut CallToolResponse) {
    if enabled(McpExtension::Labels)
        && let CallToolResponse::Complete(CallToolResult {
            meta: Some(meta), ..
        }) = response
    {
        meta.0.remove(LABELS_KEY);
    }
}

/// Labels for an answer of one of Labby's own services. `None` says only that
/// Labby does not label it, not that it is public.
fn service_labels(service: &str, action: &str) -> Option<Value> {
    if matches!(action, "help" | "schema") {
        return None;
    }
    match service {
        "access" | "artifacts" | "stash" => Some(json!({"sensitive": true})),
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

/// Put the labels of a whole run on its answer.
pub(crate) fn label_run(result: &mut CallToolResult, labels: Map<String, Value>) {
    if !labels.is_empty() {
        meta(&mut result.meta).extend(labels);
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

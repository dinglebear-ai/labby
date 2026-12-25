//! What a question about a tool call shows of the change it is for, from the
//! ACP content that came with the question or, before it, with the call.

use serde_json::{Value, json};

use super::turns::{content_blocks, count_lines, field, file_uri, text};

fn is_diff(entry: &Value) -> bool {
    text(entry, "type") == Some("diff")
}

/// The entries of newly arrived `content` that describe the change. Text that
/// comes while the call `runs` is what it printed.
pub(super) fn describing(content: &[Value], runs: bool) -> Vec<Value> {
    let kept = content.iter().filter(|entry| !runs || is_diff(entry));
    kept.cloned().collect()
}

/// The diffs as AHP's edits, with the texts in their addresses: no file has the
/// new one yet, and the old one can be a part of the file.
pub(super) fn edits(content: &[Value]) -> Vec<Value> {
    let edit = |diff: &Value| {
        let uri = file_uri(text(diff, "path")?);
        let side = |body: &str| {
            json!({"uri": uri, "content": {
                "uri": crate::host::text_uri(body),
                "sizeHint": body.len(),
                "contentType": "text/plain",
            }})
        };
        let after = text(diff, "newText").unwrap_or_default();
        let mut edit = json!({"after": side(after)});
        match text(diff, "oldText") {
            Some(before) => edit["before"] = side(before),
            None => edit["diff"] = json!({"added": count_lines(after), "removed": 0}),
        }
        Some(edit)
    };
    content
        .iter()
        .filter(|entry| is_diff(entry))
        .filter_map(edit)
        .collect()
}

/// The texts beside the diffs, such as a patch, without those the client shows
/// already: one in `shown`, or a field of the call's `input`.
pub(super) fn texts(content: &[Value], shown: &[&str], input: Option<&Value>) -> Vec<String> {
    let others: Vec<&Value> = content.iter().filter(|entry| !is_diff(entry)).collect();
    let is_shown = |body: &str| {
        let mut fields = input.and_then(Value::as_object).into_iter().flatten();
        let same = |other: &str| other.trim() == body.trim();
        body.trim().is_empty()
            || shown.iter().any(|other| same(other))
            || fields.any(|(_, value)| value.as_str().is_some_and(same))
    };
    content_blocks(&json!({"content": others}))
        .iter()
        .filter_map(|block| text(block, "text"))
        .filter(|body| !is_shown(body))
        .map(str::to_owned)
        .collect()
}

/// The content list of an ACP update, if it has one.
pub(super) fn content_of(update: &Value) -> Option<&Vec<Value>> {
    field(update, "content").as_array()
}

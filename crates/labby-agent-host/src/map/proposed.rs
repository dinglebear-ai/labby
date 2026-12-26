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

/// How the note about a diff that cannot be shown starts.
const UNREADABLE: &str = "A file change that could not be read";

/// Whether a result's block is such a note, which is nothing the tool said.
pub(super) fn is_note(block: &Value) -> bool {
    text(block, "text").is_some_and(|body| body.starts_with(UNREADABLE))
}

/// What to say of a diff that lacks its path or its new text, or whose old text
/// is none. Shown as it is, it would be another change than the agent makes.
pub(super) fn unreadable(diff: &Value) -> Option<String> {
    let old = field(diff, "oldText");
    let path = text(diff, "path");
    let whole =
        path.is_some() && text(diff, "newText").is_some() && (old.is_null() || old.is_string());
    (!whole).then(|| named(UNREADABLE, [path]))
}

/// `what`, with those of the `facts` about it that the agent gave, on one line.
fn named<const N: usize>(what: &str, facts: [Option<&str>; N]) -> String {
    let facts = facts
        .into_iter()
        .flatten()
        .filter(|it| !it.trim().is_empty());
    let facts: Vec<String> = facts.map(|it| it.replace(char::is_control, " ")).collect();
    if facts.is_empty() {
        what.to_owned()
    } else {
        format!("{what} ({})", facts.join(", "))
    }
}

/// The content that is neither an edit nor a text, which AHP's question has no
/// place for, as one text that names it.
pub(super) fn left_out(content: &[Value]) -> Option<String> {
    let line = |entry: &Value| {
        // Only the text in a content entry shows.
        let shows = text(entry, "type") == Some("content");
        let block = match text(entry, "type") {
            Some("diff") => return unreadable(entry),
            // These refer to what the client shows elsewhere.
            Some("terminal" | "session") => return None,
            Some("content") => field(entry, "content"),
            _ => entry,
        };
        let mime = text(block, "mimeType");
        // The data in an address is no address to show.
        let is_data = |uri: &str| {
            uri.get(..5)
                .is_some_and(|scheme| scheme.eq_ignore_ascii_case("data:"))
        };
        let uri = |of| {
            text(of, "uri").map(|uri| match uri.split_once(',') {
                Some((kind, _)) if is_data(kind) => kind,
                _ => uri,
            })
        };
        Some(match text(block, "type") {
            Some("text") if shows && text(block, "text").is_some() => return None,
            Some("text") => "A text that could not be read".to_owned(),
            Some("image") => named("An image", [mime]),
            Some("audio") => named("A sound", [mime]),
            Some("resource_link") => named("A link", [text(block, "name"), uri(block)]),
            Some("resource") => {
                let file = field(block, "resource");
                if shows && text(file, "text").is_some() {
                    return None;
                }
                named("A file", [uri(file), text(file, "mimeType")])
            }
            other => named("Content of an unknown type", [other]),
        })
    };
    let lines: Vec<String> = content.iter().filter_map(line).collect();
    (!lines.is_empty()).then(|| {
        let lines = lines.join("\n- ");
        format!("The agent also sent, which cannot be shown here:\n- {lines}")
    })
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
        let after = text(diff, "newText")?;
        let mut edit = json!({"after": side(after)});
        match text(diff, "oldText") {
            Some(before) => edit["before"] = side(before),
            None => edit["diff"] = json!({"added": count_lines(after), "removed": 0}),
        }
        Some(edit)
    };
    content
        .iter()
        .filter(|entry| is_diff(entry) && unreadable(entry).is_none())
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

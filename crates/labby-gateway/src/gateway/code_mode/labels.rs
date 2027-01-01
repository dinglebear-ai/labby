//! Labels on the Code Mode call path: note them, and ask before a call that
//! cannot be undone. The rules are in [`crate::labels`].

use labby_codemode::labels::{BASIC_SCHEME, LabelSource, RunLabels};
use labby_codemode::{CodeModeCallError, RunInput};
use rmcp::model::{CallToolResult, Tool};
use serde_json::{Map, Value, json};

use crate::labels::{LabelRules, Undo, UndoLabel, ask_before_irreversible, claimed_annotations};

/// Note the labels of a tool that is about to be called, and ask the person
/// first when one says the call cannot be undone. ID is the name the script
/// used: a tool behind a linked Labby is not called after UPSTREAM.
pub(super) async fn before_call(
    run: &RunLabels,
    rules: &LabelRules,
    upstream: &str,
    id: &str,
    tool: &Tool,
    undo: Option<&UndoLabel>,
    arguments: &Map<String, Value>,
    input: Option<(&RunInput, &str)>,
) -> Result<(), Box<CodeModeCallError>> {
    if let Some(label) = undo {
        run.note_tool(id, label.scheme, label.value.clone(), label.source.clone());
    }
    for (scheme, value) in claimed_annotations(tool) {
        run.note_tool(
            id,
            scheme,
            value.clone(),
            LabelSource::Server(upstream.to_owned()),
        );
    }
    if let Some(label) = undo.filter(|label| label.undo == Undo::Impossible) {
        // `input` holds a prefix that is unique in the run. A server's own
        // questions put a round after it, never a name.
        let key = input.map_or_else(String::new, |(_, prefix)| format!("labby.{prefix}.undo"));
        ask_before_irreversible(id, arguments, label, input.map(|(input, _)| input), &key).await?;
    }
    if rules.sensitive(upstream, id, tool) {
        // Noted before the answer: a call that fails may still have shown it.
        run.note_answer(
            id,
            BASIC_SCHEME,
            json!({"sensitive": true}),
            LabelSource::Settings,
        );
    }
    Ok(())
}

/// Note the labels on ANSWER as it arrived, also when it reports an error.
pub(super) fn note_answer(run: &RunLabels, id: &str, answer: &CallToolResult, from: LabelSource) {
    if let Ok(answer) = serde_json::to_value(answer) {
        run.note_result(id, &answer, &from);
    }
}

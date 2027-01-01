//! Labels on the Code Mode call path: note them, and ask before a call that
//! cannot be undone. The rules are in [`crate::labels`].

use labby_codemode::labels::{BASIC_SCHEME, DATA_LABELS_KEY, LabelSource, LabelSubject, RunLabels};
use labby_codemode::{CodeModeCallError, ExecCtx, RunInput};
use labby_runtime::error::ToolError;
use rmcp::model::{CallToolResult, Tool};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

use crate::labels::{
    CalledTool, LABELS_KEY, LabelRules, Reach, Undo, UndoLabel, ask_before_irreversible,
    tool_claims,
};

/// Note every label in the definition of a tool that is about to be called.
pub(super) fn note_claims(run: &RunLabels, id: &str, tool: &Tool, source: &LabelSource) {
    for claim in tool_claims(tool) {
        match claim.about {
            LabelSubject::Tool => run.note_tool(id, &claim.scheme, claim.value, source.clone()),
            LabelSubject::Answer => {
                run.note_answer(id, &claim.scheme, claim.value, source.clone());
            }
        }
    }
}

/// Note what the settings say about the tool, and ask the person first when
/// UNDO says that the call cannot be undone.
pub(super) async fn before_call(
    run: &RunLabels,
    rules: &LabelRules,
    called: &CalledTool,
    undo: Option<&UndoLabel>,
    arguments: &Map<String, Value>,
    input: Option<(&RunInput, &str)>,
) -> Result<(), Box<CodeModeCallError>> {
    let id = called.shown.as_str();
    if let Some(label) =
        undo.filter(|label| label.source == LabelSource::Settings && label.reaches == Reach::Itself)
    {
        run.note_tool(id, label.scheme, label.value.clone(), LabelSource::Settings);
    }
    if let Some(label) = undo.filter(|label| label.undo == Undo::Impossible) {
        // `input` holds a prefix that is unique in the run. A server's own
        // questions put a round after it, never a name.
        let key = input.map_or_else(String::new, |(_, prefix)| format!("labby.{prefix}.undo"));
        // A call that a server refused until the person signed in was never
        // made, so their yes still holds for the same call.
        let first = input.and_then(|(_, prefix)| prefix.strip_suffix(REPEATED));
        let about = digest(called, arguments, label);
        let agreed =
            first.is_some_and(|first| run.take_agreed(&format!("labby.{first}.undo"), &about));
        if agreed {
            note_sensitive(run, rules, called);
            return Ok(());
        }
        ask_before_irreversible(
            id,
            arguments,
            label,
            input.map(|(input, _)| input),
            &key,
            run,
        )
        .await?;
        if input.is_some() {
            run.agree(&key, about);
        }
    }
    // Noted before the answer: a call that fails may still have shown it.
    note_sensitive(run, rules, called);
    Ok(())
}

/// Whether the settings ask the person before every call of Labby's own SERVICE.
pub(super) fn own_service_asks(service: &str) -> bool {
    LabelRules::current().is_some_and(|rules| {
        let namespace = super::native::NATIVE_NAMESPACE;
        let called = CalledTool::new(namespace, &format!("{namespace}::{service}"), service);
        rules
            .undo(&called)
            .is_some_and(|label| label.undo == Undo::Impossible)
    })
}

/// Ends the prefix of a call's questions when the call is repeated after a
/// sign-in, since each question of a run needs its own key.
pub(super) const REPEATED: &str = ".again";

/// Everything a question about CALLED depends on, in short.
fn digest(called: &CalledTool, arguments: &Map<String, Value>, label: &UndoLabel) -> [u8; 32] {
    let label = format!("{label:?}");
    let about = json!([called.server, called.shown, arguments, label]);
    Sha256::digest(about.to_string().as_bytes()).into()
}

/// Note what the settings say about the answers of CALLED.
pub(super) fn note_sensitive(run: &RunLabels, rules: &LabelRules, called: &CalledTool) {
    if rules.sensitive(called) {
        run.note_answer(
            &called.shown,
            BASIC_SCHEME,
            json!({"sensitive": true}),
            LabelSource::Settings,
        );
    }
}

/// The same for METHOD of SERVER, which a script calls without a tool. INNER is
/// the server behind a linked Labby that it goes to, if it does.
pub(super) async fn before_method(
    ctx: &ExecCtx,
    server: &str,
    inner: Option<&str>,
    method: &str,
    arguments: &Map<String, Value>,
) -> Result<(), ToolError> {
    let Some(rules) = LabelRules::current() else {
        return Ok(());
    };
    let tool = inner.map_or_else(|| method.to_owned(), |inner| format!("{inner}::{method}"));
    let called = CalledTool::new(server, &format!("{server}::{tool}"), &tool);
    before_rule(ctx, &rules, &called, arguments)
        .await
        .map_err(|error| error.into_contract_tool_error())
}

/// The same for a write to the Stash that is no call of its tool.
pub(super) async fn before_stash_write(
    ctx: &ExecCtx,
    arguments: &Map<String, Value>,
) -> Result<(), ToolError> {
    let namespace = super::native::NATIVE_NAMESPACE;
    before_method(ctx, namespace, None, "stash", arguments).await
}

/// Ask by what the settings alone say of CALLED.
async fn before_rule(
    ctx: &ExecCtx,
    rules: &LabelRules,
    called: &CalledTool,
    arguments: &Map<String, Value>,
) -> Result<(), Box<CodeModeCallError>> {
    let prefix = format!("cm{}", ctx.seq);
    before_call(
        &ctx.labels,
        rules,
        called,
        rules.undo(called).as_ref(),
        arguments,
        ctx.input.as_ref().map(|input| (input, prefix.as_str())),
    )
    .await
}

/// The same for a call of `state`, `git` or `openapi`, which no
/// server defines: only the settings label those.
pub(super) async fn before_local_call(
    ctx: &ExecCtx,
    id: &str,
    params: &Value,
) -> Result<(), Box<CodeModeCallError>> {
    let Some(rules) = LabelRules::current() else {
        return Ok(());
    };
    let Some((namespace, tool)) = labby_codemode::split_namespaced_id(id) else {
        return Ok(());
    };
    // Spaces around the id make no other call of it.
    let (namespace, tool) = (namespace.trim(), tool.trim());
    let called = CalledTool::new(namespace, &format!("{namespace}::{tool}"), tool);
    let arguments = match params {
        Value::Object(arguments) => arguments.clone(),
        other => Map::from_iter([("params".to_owned(), other.clone())]),
    };
    before_rule(ctx, &rules, &called, &arguments).await
}

/// Note the labels on a connected server's ANSWER as it arrived, also when it
/// reports an error. What a linked Labby says its own run touched is a claim of
/// that server here.
pub(super) fn note_answer(run: &RunLabels, id: &str, answer: &CallToolResult, server: &str) {
    let source = LabelSource::Server(server.to_owned());
    if let Ok(value) = serde_json::to_value(answer) {
        run.note_result(id, &value, &source);
    }
    let Some(account) = account(answer) else {
        return;
    };
    let combined = schemes(answer);
    for label in account["labels"].as_array().into_iter().flatten() {
        if let Some(on) = label.get("on").and_then(Value::as_str)
            && let Some(scheme) = label.get("scheme").and_then(Value::as_str)
            && labby_codemode::labels::is_scheme_id(scheme)
            && let Some(value) = label.get("value")
        {
            // An answer label equal to the combined one is noted above.
            match label.get("about").and_then(Value::as_str) {
                Some("tool") => run.note_tool(on, scheme, value.clone(), source.clone()),
                Some("answer") if combined.get(scheme) != Some(value) => {
                    run.note_answer(on, scheme, value.clone(), source.clone());
                }
                _ => {}
            }
        }
    }
    run.note_omitted(omitted(account));
}

/// Note the labels on an answer of one of Labby's own services. A nested run's
/// account keeps the sources it names, since this Labby wrote it.
pub(super) fn note_own_answer(run: &RunLabels, id: &str, answer: &CallToolResult) {
    if LabelRules::current().is_none() {
        return;
    }
    if let Some(account) = account(answer) {
        run.absorb(schemes(answer), &account["labels"], omitted(account));
    } else if let Ok(value) = serde_json::to_value(answer) {
        run.note_result(id, &value, &LabelSource::Labby);
    }
}

fn account(answer: &CallToolResult) -> Option<&Value> {
    answer.meta.as_ref()?.0.get(LABELS_KEY)
}

fn omitted(account: &Value) -> u64 {
    account.get("omitted").and_then(Value::as_u64).unwrap_or(0)
}

fn schemes(answer: &CallToolResult) -> &Value {
    answer
        .meta
        .as_ref()
        .and_then(|meta| meta.0.get(DATA_LABELS_KEY)?.get("schemes"))
        .unwrap_or(&Value::Null)
}

#[cfg(test)]
#[path = "labels_tests.rs"]
mod tests;

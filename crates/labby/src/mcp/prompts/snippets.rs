//! Saved snippets as prompts: one general entry, and one for each pinned snippet.

use labby_codemode::snippet::store::{SnippetInfo, SnippetInputSpec, SnippetInputType};
use rmcp::model::{CompletionInfo, GetPromptResult, Prompt, PromptArgument};
use serde_json::{Map, Value};

use super::{
    Arguments, RUN_SNIPPET, Reach, argument, catalog, invalid, no_suggestions, object_argument,
    short, suggestions, unknown, user_message,
};
use crate::dispatch::error::ToolError;

pub(super) fn prompt() -> Prompt {
    Prompt::new(
        RUN_SNIPPET,
        Some("Run one of your saved snippets. Leave the snippet out to choose from the list."),
        Some(vec![
            PromptArgument::new("snippet")
                .with_description("Name of the snippet. Leave it out to see them all")
                .with_required(false),
            PromptArgument::new("inputs")
                .with_description("What the snippet needs, as a JSON object")
                .with_required(false),
        ]),
    )
    .with_title("Run a snippet")
}

/// The snippets that the caller's agent can run, from `snippets.list`.
pub(super) async fn list(reach: &Reach<'_>) -> Result<Vec<SnippetInfo>, ToolError> {
    if !reach.can_run_snippets() {
        return Ok(Vec::new());
    }
    let mut snippets = reach.server.caller_snippets(reach.context).await?;
    snippets.retain(|snippet| !snippet.shadowed && snippet.agent_access);
    Ok(snippets)
}

pub(super) async fn suggest(reach: &Reach<'_>, typed: &str) -> CompletionInfo {
    match list(reach).await {
        Ok(snippets) => suggestions(
            snippets
                .into_iter()
                .map(|snippet| (snippet.name.clone(), snippet.name)),
            typed,
        ),
        Err(_) => no_suggestions(),
    }
}

pub(super) async fn get(
    reach: &Reach<'_>,
    arguments: &Arguments,
) -> Result<GetPromptResult, ToolError> {
    let snippets = list(reach).await?;
    let Some(wanted) = argument(arguments, "snippet") else {
        return Ok(choices(reach, &snippets));
    };
    let inputs = object_argument(arguments, "inputs")?;
    let Some(snippet) = snippets.iter().find(|snippet| snippet.name == wanted) else {
        return Err(unknown(
            "snippet",
            "snippet",
            wanted,
            snippets.iter().map(|snippet| snippet.name.as_str()),
        ));
    };
    if let Some(extra) = inputs
        .keys()
        .find(|name| !snippet.inputs.is_empty() && !snippet.inputs.contains_key(*name))
    {
        return Err(invalid(
            "inputs",
            format!(
                "Snippet `{wanted}` has no input `{extra}`. It takes {}.",
                snippet
                    .inputs
                    .keys()
                    .map(|name| format!("`{name}`"))
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
        ));
    }
    Ok(render(reach, snippet, inputs))
}

fn needed(spec: &SnippetInputSpec) -> bool {
    spec.required && spec.default.is_none()
}

fn type_name(ty: SnippetInputType) -> &'static str {
    match ty {
        SnippetInputType::String => "text",
        SnippetInputType::Integer => "whole number",
        SnippetInputType::Number => "number",
        SnippetInputType::Boolean => "true or false",
        SnippetInputType::Object => "JSON object",
        SnippetInputType::Array => "JSON list",
        SnippetInputType::Json => "JSON",
    }
}

fn input_row(name: &str, spec: &SnippetInputSpec) -> String {
    let mut row = format!("`{name}` ({}", type_name(spec.ty));
    if needed(spec) {
        row.push_str(", required");
    }
    if let Some(default) = &spec.default {
        row.push_str(&format!(", otherwise {default}"));
    }
    row.push(')');
    if let Some(description) = &spec.description {
        row.push_str(": ");
        row.push_str(description);
    }
    row
}

fn render(reach: &Reach<'_>, snippet: &SnippetInfo, inputs: Map<String, Value>) -> GetPromptResult {
    let name = &snippet.name;
    let mut text = format!("Run my saved Labby snippet `{name}`.\n");
    if let Some(description) = &snippet.description {
        text.push_str(&format!("\n{description}\n"));
    }
    if !snippet.inputs.is_empty() {
        text.push_str("\nIts inputs:\n");
        text.push_str(&catalog(
            snippet
                .inputs
                .iter()
                .map(|(name, spec)| input_row(name, spec)),
        ));
        let missing: Vec<String> = snippet
            .inputs
            .iter()
            .filter(|(name, spec)| needed(spec) && !inputs.contains_key(*name))
            .map(|(name, _)| format!("`{name}`"))
            .collect();
        if !missing.is_empty() {
            text.push_str(&format!(
                "\nStill needed: {}. Take them from our chat, or ask me.\n",
                missing.join(", ")
            ));
        }
    }
    let mut params = Map::new();
    params.insert("name".to_owned(), name.clone().into());
    params.insert("params".to_owned(), Value::Object(inputs));
    text.push('\n');
    text.push_str(&reach.call_text("snippets", "snippets.exec", &params));
    text.push_str("\n\nThen tell me what came out.");
    user_message(format!("Run the snippet {name}"), text)
}

fn choices(reach: &Reach<'_>, snippets: &[SnippetInfo]) -> GetPromptResult {
    if snippets.is_empty() {
        return user_message(
            "Run a snippet".to_owned(),
            "I wanted to run a saved snippet, but Labby has none that I can run here. Tell me so."
                .to_owned(),
        );
    }
    let rows = snippets.iter().map(|snippet| {
        let inputs: Vec<String> = snippet
            .inputs
            .iter()
            .map(|(name, spec)| format!("{name}{}", if needed(spec) { " (required)" } else { "" }))
            .collect();
        let mut row = format!(
            "`{}`: {}",
            snippet.name,
            short(snippet.description.as_deref().unwrap_or("no description"))
        );
        if !inputs.is_empty() {
            row.push_str(&format!(" Inputs: {}.", inputs.join(", ")));
        }
        row
    });
    let mut params = Map::new();
    params.insert("name".to_owned(), "<name of the snippet>".into());
    params.insert("params".to_owned(), Value::Object(Map::new()));
    let text = format!(
        "Help me pick one of my saved Labby snippets. If our chat already shows which one I need, run it. Otherwise suggest a few that could help and ask me.\n\nMy snippets:\n{}\nTo run one: {}",
        catalog(rows),
        reach.call_text("snippets", "snippets.exec", &params)
    );
    user_message("Choose a snippet".to_owned(), text)
}

pub(super) fn pinned_name(snippet: &str) -> String {
    format!("snippet-{snippet}")
}

pub(super) fn pinned(snippet: &SnippetInfo) -> Prompt {
    // Apps that take arguments by position need the required ones first.
    let (first, rest): (Vec<_>, Vec<_>) = snippet.inputs.iter().partition(|(_, spec)| needed(spec));
    let arguments = first
        .into_iter()
        .chain(rest)
        .map(|(name, spec)| {
            let description = match &spec.description {
                Some(text) => format!("{text} ({})", type_name(spec.ty)),
                None => type_name(spec.ty).to_owned(),
            };
            PromptArgument::new(name)
                .with_description(description)
                .with_required(needed(spec))
        })
        .collect();
    Prompt::new(
        pinned_name(&snippet.name),
        Some(short(
            snippet
                .description
                .as_deref()
                .unwrap_or("Run this saved snippet"),
        )),
        Some(arguments),
    )
    .with_title(format!("Snippet: {}", snippet.name))
}

/// Read what a person typed for one input as the type the snippet declares.
fn typed_value(name: &str, spec: &SnippetInputSpec, text: &str) -> Result<Value, ToolError> {
    let parsed = serde_json::from_str::<Value>(text).ok();
    if spec.nullable && parsed.as_ref().is_some_and(Value::is_null) {
        return Ok(Value::Null);
    }
    let value = match spec.ty {
        SnippetInputType::String => return Ok(text.into()),
        SnippetInputType::Json => return Ok(parsed.unwrap_or_else(|| text.into())),
        SnippetInputType::Integer => parsed.filter(|value| value.is_i64() || value.is_u64()),
        SnippetInputType::Number => parsed.filter(Value::is_number),
        SnippetInputType::Boolean => match text.to_ascii_lowercase().as_str() {
            "true" | "yes" => Some(true.into()),
            "false" | "no" => Some(false.into()),
            _ => None,
        },
        SnippetInputType::Object => parsed.filter(Value::is_object),
        SnippetInputType::Array => parsed.filter(Value::is_array),
    };
    value.ok_or_else(|| invalid(name, format!("`{name}` must be a {}.", type_name(spec.ty))))
}

pub(super) async fn get_pinned(
    reach: &Reach<'_>,
    wanted: &str,
    arguments: &Arguments,
) -> Result<Option<GetPromptResult>, ToolError> {
    let snippets = list(reach).await?;
    let Some(snippet) = snippets.iter().find(|snippet| snippet.name == wanted) else {
        return Ok(None);
    };
    let mut inputs = Map::new();
    for (name, spec) in &snippet.inputs {
        match argument(arguments, name) {
            Some(text) => {
                inputs.insert(name.clone(), typed_value(name, spec, text)?);
            }
            None if needed(spec) => {
                return Err(ToolError::MissingParam {
                    message: format!("Snippet `{wanted}` needs `{name}`."),
                    param: name.clone(),
                });
            }
            None => {}
        }
    }
    Ok(Some(render(reach, snippet, inputs)))
}

/// A pinned snippet's own inputs: only a yes-or-no one has known values.
pub(super) async fn suggest_pinned(
    reach: &Reach<'_>,
    prompt: &str,
    argument: &str,
    typed: &str,
) -> CompletionInfo {
    let Some(wanted) = prompt.strip_prefix("snippet-") else {
        return no_suggestions();
    };
    let snippets = list(reach).await.unwrap_or_default();
    let boolean = snippets
        .iter()
        .find(|snippet| snippet.name == wanted)
        .and_then(|snippet| snippet.inputs.get(argument))
        .is_some_and(|spec| spec.ty == SnippetInputType::Boolean);
    if !boolean {
        return no_suggestions();
    }
    suggestions(
        ["true", "false"].map(|value| (value.to_owned(), value.to_owned())),
        typed,
    )
}

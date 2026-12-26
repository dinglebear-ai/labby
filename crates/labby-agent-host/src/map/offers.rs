//! What the agent offers for the next message: slash commands, as AHP
//! completions, and the prompts it suggests.

use ahp_types::commands::CompletionItem;
use serde_json::{Value, json};

use super::turns::{field, text};
use crate::SessionId;

/// Most commands kept for a session.
const MAX_COMMANDS: usize = 1_024;

/// Most completions one answer lists; typing more of the name narrows them.
const MAX_COMPLETIONS: usize = 100;

/// Most suggestions kept, and the longest one. Clients get them again with
/// every `session/metaChanged`.
const MAX_SUGGESTIONS: usize = 8;
const MAX_SUGGESTION_BYTES: usize = 8 * 1_024;

/// The session `_meta` key that lists the prompts the agent suggests.
pub(crate) const SUGGESTIONS_KEY: &str = "acpSuggestions";

/// The named commands of an `available_commands_update`, which replace the
/// session's list.
pub(super) fn commands(session: &SessionId, update: &Value) -> Vec<Value> {
    let listed = field(update, "availableCommands").as_array();
    let named: Vec<Value> = listed
        .into_iter()
        .flatten()
        .filter(|command| text(command, "name").is_some_and(|name| !name.is_empty()))
        .cloned()
        .collect();
    if named.len() > MAX_COMMANDS {
        tracing::warn!(
            surface = "agent_host",
            %session,
            commands = named.len(),
            limit = MAX_COMMANDS,
            "the agent lists more commands than the host keeps"
        );
    }
    named.into_iter().take(MAX_COMMANDS).collect()
}

/// The suggestions of a `prompt_suggestions_update`, likeliest first, which
/// replace the session's list. An empty list withdraws them.
pub(super) fn suggestions(session: &SessionId, update: &Value) -> Vec<Value> {
    let listed = field(update, "suggestions").as_array();
    let usable: Vec<Value> = listed
        .into_iter()
        .flatten()
        .filter(|suggestion| {
            field(suggestion, "prompt")
                .as_array()
                .is_some_and(|blocks| blocks.iter().any(says_something))
                && suggestion.to_string().len() <= MAX_SUGGESTION_BYTES
        })
        .take(MAX_SUGGESTIONS)
        .cloned()
        .collect();
    let left_out = listed.map_or(0, Vec::len) - usable.len();
    if left_out > 0 {
        tracing::warn!(
            surface = "agent_host",
            %session,
            left_out,
            "prompt suggestions left out: empty, too long or too many"
        );
    }
    usable
}

/// Whether a prompt block is more than blank text.
fn says_something(block: &Value) -> bool {
    text(block, "type") != Some("text")
        || text(block, "text").is_some_and(|text| !text.trim().is_empty())
}

/// The commands that complete `input` at `offset`, in UTF-16 units. ACP takes
/// a command only at the start of a prompt, so only a leading `/` completes.
/// Names that start with what was typed come before names that contain it.
pub(super) fn completions(commands: &[Value], input: &str, offset: usize) -> Vec<CompletionItem> {
    let Some(rest) = input.strip_prefix('/') else {
        return Vec::new();
    };
    let word = rest.split(char::is_whitespace).next().unwrap_or_default();
    let end = 1 + word.encode_utf16().count();
    if offset == 0 || offset > end {
        return Vec::new();
    }
    let mut units = 1;
    let typed: String = word
        .chars()
        .take_while(|c| {
            units += c.len_utf16();
            units <= offset
        })
        .flat_map(char::to_lowercase)
        .collect();
    let place =
        |command: &Value| text(command, "name").and_then(|name| name.to_lowercase().find(&typed));
    let starting = commands.iter().filter(|command| place(command) == Some(0));
    let containing = commands
        .iter()
        .filter(|command| place(command).is_some_and(|at| at > 0));
    starting
        .chain(containing)
        .take(MAX_COMPLETIONS)
        .filter_map(|command| {
            let label = format!("/{}", text(command, "name")?);
            // Room for the command's input, unless the text already goes on.
            let space = if word.len() == rest.len() { " " } else { "" };
            serde_json::from_value(json!({
                "insertText": format!("{label}{space}"),
                "rangeStart": 0,
                "rangeEnd": end,
                "attachment": {
                    "type": "simple",
                    "label": label,
                    "displayKind": "command",
                    "_meta": {"acpCommand": command},
                },
            }))
            .ok()
        })
        .collect()
}

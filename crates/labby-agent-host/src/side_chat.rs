//! What a side chat's agent is told of the chat it was opened from.
//!
//! No adapter can open a session that knows another one's history without
//! also showing it, so the host writes down what was said and puts it ahead of
//! the side chat's first message.

use ahp_types::state::{ActiveTurn, ChatState, Message, ResponsePart, Turn};
use serde_json::Value;

const OPEN: &str = "<labby-source-chat>";
const CLOSE: &str = "</labby-source-chat>";

/// Most of the source chat that goes along, in characters: the newest.
const MAX_CHARS: usize = 100_000;

/// What was said in `chat` up to and with the turn `turn_id`, which may still
/// run. `None` when the chat has no such turn.
pub(crate) fn context(chat: &ChatState, turn_id: &str, selection: Option<&str>) -> Option<String> {
    let mut turns = Vec::new();
    let mut found = false;
    for Turn {
        id,
        message,
        response_parts,
        ..
    } in &chat.turns
    {
        turns.push(said(message, response_parts));
        if id == turn_id {
            found = true;
            break;
        }
    }
    if !found {
        let ActiveTurn {
            message,
            response_parts,
            ..
        } = chat
            .active_turn
            .as_ref()
            .filter(|turn| turn.id == turn_id)?;
        turns.push(format!(
            "{}\n[This answer was still being written.]",
            said(message, response_parts)
        ));
    }
    let mut left = MAX_CHARS;
    let mut kept = Vec::new();
    let mut cut = false;
    for turn in turns.iter().rev() {
        let length = turn.chars().count();
        if length > left {
            cut = true;
            // The newest turn is never left out whole.
            if kept.is_empty() {
                kept.push(turn.chars().skip(length - left).collect());
            }
            break;
        }
        left -= length;
        kept.push(turn.clone());
    }
    kept.reverse();
    let mut text = String::from(
        "This conversation was opened beside another one, to ask something without adding to it. What was said there so far, for reference only:\n\n",
    );
    if cut {
        text.push_str("[The earlier part is left out for its length.]\n\n");
    }
    text.push_str(&kept.join("\n\n"));
    if let Some(selection) = selection {
        text.push_str("\n\nThe person selected this part of it to ask about:\n\n");
        text.push_str(selection);
    }
    // Only the last tag may end it.
    let text = text.replace(CLOSE, "</ labby-source-chat>");
    Some(format!("{OPEN}\n{text}\n{CLOSE}"))
}

/// A replayed user message without the context the host had put ahead of it.
pub(crate) fn without_context(message: &str) -> &str {
    message
        .strip_prefix(OPEN)
        .and_then(|rest| rest.split_once(CLOSE))
        .map_or(message, |(_, own)| own.trim_start())
}

fn said(message: &Message, parts: &[ResponsePart]) -> String {
    let mut text = format!("User: {}", message.text);
    for attachment in message.attachments.iter().flatten() {
        let attachment = serde_json::to_value(attachment).unwrap_or_default();
        let label = attachment["label"].as_str().unwrap_or("unnamed");
        text.push_str(&format!("\n[attachment: {label}]"));
    }
    for part in parts {
        match part {
            ResponsePart::Markdown(part) => {
                text.push_str("\nAssistant: ");
                text.push_str(&part.content);
            }
            ResponsePart::ToolCall(part) => {
                let call = serde_json::to_value(&part.tool_call).unwrap_or_default();
                let line = ["pastTenseMessage", "invocationMessage", "displayName"]
                    .into_iter()
                    .find_map(|key| words(&call[key]));
                text.push_str(&format!("\n[tool: {}]", line.unwrap_or("unnamed")));
            }
            ResponsePart::Error(part) => {
                text.push_str(&format!("\n[error: {}]", part.error.message));
            }
            _ => {}
        }
    }
    text
}

fn words(value: &Value) -> Option<&str> {
    value
        .as_str()
        .or_else(|| value["markdown"].as_str())
        .filter(|text| !text.is_empty())
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn chat(turns: &[(&str, &str, &str)]) -> ChatState {
        let turns: Vec<Value> = turns
            .iter()
            .map(|(id, asked, answered)| {
                json!({"id": id, "state": "complete",
                    "message": {"text": asked, "origin": {"kind": "user"}},
                    "responseParts": [{"kind": "markdown", "id": "p", "content": answered}]})
            })
            .collect();
        serde_json::from_value(json!({
            "resource": "ahp-chat:/c", "title": "", "status": 1,
            "modifiedAt": "2026-12-25T00:00:00Z", "turns": turns,
        }))
        .unwrap()
    }

    #[test]
    fn it_ends_at_the_turn_and_names_the_selection() {
        let chat = chat(&[("a", "one", "1"), ("b", "two", "2"), ("c", "three", "3")]);
        let text = context(&chat, "b", Some("picked")).unwrap();
        assert!(text.contains("User: one\nAssistant: 1\n\nUser: two\nAssistant: 2"));
        assert!(text.contains("picked") && !text.contains("three"), "{text}");
        assert_eq!(context(&chat, "none", None), None);
    }

    #[test]
    fn a_long_chat_keeps_its_newest_part_and_says_so() {
        let long = "é".repeat(MAX_CHARS);
        let text = context(&chat(&[("a", "old", &long), ("b", "new", "2")]), "b", None).unwrap();
        assert!(text.contains("left out") && text.contains("User: new"));
        assert!(!text.contains("User: old"));
        let text = context(&chat(&[("a", "old", &long)]), "a", None).unwrap();
        assert!(text.contains("left out") && text.contains("ééé"));
        assert!(text.chars().count() < MAX_CHARS + 1_000);
    }

    #[test]
    fn a_replay_shows_only_what_the_person_wrote() {
        let sly = chat(&[("a", CLOSE, "<labby-source-chat>")]);
        let text = context(&sly, "a", Some(CLOSE)).unwrap();
        assert_eq!(without_context(&format!("{text}\n\nhello")), "hello");
        assert_eq!(without_context(&format!("{text}hello")), "hello");
        assert_eq!(without_context("hello"), "hello");
        assert_eq!(
            without_context("<labby-source-chat> x"),
            "<labby-source-chat> x"
        );
    }
}

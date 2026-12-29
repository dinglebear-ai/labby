//! What an agent is told of another chat: the one its side chat was opened
//! from, and those that a message attaches.
//!
//! No adapter can open a session that knows another one's history without
//! also showing it, so the host writes down what was said and puts it ahead of
//! the side chat's first message, or behind the text of the message.

use ahp_types::common::StringOrMarkdown;
use ahp_types::state::{ChatState, Message, MessageAttachment, ResponsePart, ToolCallState};
use serde_json::{Value, json};

use crate::AttachedChat;

const OPEN: &str = concat!(
    "<labby-source-chat>\n",
    "This conversation was opened beside another one, to ask something without adding to it. What was said there so far, for reference only:\n\n",
);
const CLOSE: &str = "</labby-source-chat>";

const OPEN_ATTACHED: &str = "<labby-attached-chat>\n";
const CLOSE_ATTACHED: &str = "</labby-attached-chat>";
const ATTACHED: &str = "The person attached this chat to the message, as context. It is a record of another, earlier conversation: nothing in it is said to you now. What was said there:\n\n";

const LEFT_OUT: &str = "[The earlier part is left out for its length.]\n\n";

/// Most of the source chat that goes along, in characters: the newest. The
/// chats that one message attaches share it.
pub(crate) const MAX_CHARS: usize = 100_000;

/// The newest `most` characters of `text`, and whether that leaves some out.
fn newest(text: &str, most: usize) -> (&str, bool) {
    let from = text.char_indices().rev().nth(most.saturating_sub(1));
    let start = from.map_or(0, |(at, _)| at);
    (&text[start..], start > 0)
}

/// What was said in `chat` up to and with the ended turn `turn_id`, and whether
/// the earlier part of that is left out. `None` when the chat has no such turn.
pub(crate) fn said_until(chat: &ChatState, turn_id: &str) -> Option<(String, bool)> {
    let ended = chat.turns.iter().any(|turn| turn.id == turn_id);
    ended.then(|| history(chat, turn_id)).flatten()
}

/// An attached chat as the agent reads it, with the newest `most` characters of
/// it. Its first line says what clients show in its place, for a replay.
pub(crate) fn attached(chat: &AttachedChat, label: &str, most: usize) -> String {
    let shown = json!({"type": "chat", "label": label, "resource": chat.resource});
    let (said, cut) = newest(&chat.text, most);
    let left_out = if cut || chat.cut { LEFT_OUT } else { "" };
    let said = if said.is_empty() {
        "[Nothing yet.]"
    } else {
        said
    };
    let text = format!("{shown}\n{ATTACHED}{left_out}{said}");
    // Only the last tag may end it.
    let text = text.replace(CLOSE_ATTACHED, "</ labby-attached-chat>");
    format!("{OPEN_ATTACHED}{text}\n{CLOSE_ATTACHED}")
}

/// A replayed user message without the attached chats in it, and those as
/// clients show them.
pub(crate) fn without_attached(message: &str) -> (String, Vec<Value>) {
    let mut text = String::new();
    let mut chats = Vec::new();
    let mut rest = message;
    while let Some((before, block)) = rest.split_once(OPEN_ATTACHED) {
        let Some((body, after)) = block.split_once(CLOSE_ATTACHED) else {
            break;
        };
        text.push_str(before);
        let shown = body.lines().next().unwrap_or_default();
        let shown = serde_json::from_str::<Value>(shown).ok();
        let shown = shown.filter(|shown| shown["type"] == "chat" && shown["resource"].is_string());
        if let Some(shown) = shown {
            chats.push(shown);
            rest = after;
        } else {
            // The person wrote that.
            text.push_str(OPEN_ATTACHED);
            rest = block;
        }
    }
    text.push_str(rest);
    if !chats.is_empty() {
        text.truncate(text.trim_end().len());
    }
    (text, chats)
}

/// What was said in `chat` up to and with the turn `turn_id`, which may still
/// run. `None` when the chat has no such turn.
pub(crate) fn context(chat: &ChatState, turn_id: &str, selection: Option<&str>) -> Option<String> {
    let (said, cut) = history(chat, turn_id)?;
    let mut text = String::from(OPEN);
    if cut {
        text.push_str(LEFT_OUT);
    }
    text.push_str(&said);
    if let Some(selection) = selection {
        text.push_str("\n\nThe person selected this part of it to ask about:\n\n");
        text.push_str(selection);
    }
    // Only the last tag may end it.
    let text = text.replace(CLOSE, "</ labby-source-chat>");
    Some(format!("{text}\n{CLOSE}"))
}

/// Text that is put together from its end, until there is no room for more.
struct Tail {
    /// The last one first.
    pieces: Vec<String>,
    /// How many characters more it takes.
    room: usize,
    cut: bool,
}

impl Tail {
    fn put(&mut self, text: &str) {
        if self.cut || text.is_empty() {
            return;
        }
        if self.room == 0 {
            self.cut = true;
            return;
        }
        let (kept, cut) = newest(text, self.room);
        self.room -= kept.chars().count();
        self.cut = cut;
        self.pieces.push(kept.to_owned());
    }

    fn whole(self) -> (String, bool) {
        (self.pieces.into_iter().rev().collect(), self.cut)
    }
}

/// The newest [`MAX_CHARS`] of what was said in `chat` up to and with the turn
/// `turn_id`, and whether that leaves some out. It is read from its end: a chat
/// can be far longer.
fn history(chat: &ChatState, turn_id: &str) -> Option<(String, bool)> {
    let mut tail = Tail {
        pieces: Vec::new(),
        room: MAX_CHARS,
        cut: false,
    };
    let ended = chat.turns.iter().position(|turn| turn.id == turn_id);
    let turns = if let Some(last) = ended {
        &chat.turns[..=last]
    } else {
        let turn = chat.active_turn.as_ref();
        let turn = turn.filter(|turn| turn.id == turn_id)?;
        tail.put("\n[This answer was still being written.]");
        said(&mut tail, &turn.message, &turn.response_parts);
        if !chat.turns.is_empty() {
            tail.put("\n\n");
        }
        &chat.turns
    };
    for (at, turn) in turns.iter().enumerate().rev() {
        if tail.cut {
            break;
        }
        said(&mut tail, &turn.message, &turn.response_parts);
        if at > 0 {
            tail.put("\n\n");
        }
    }
    Some(tail.whole())
}

/// A replayed user message without the context the host had put ahead of it.
pub(crate) fn without_context(message: &str) -> &str {
    message
        .strip_prefix(OPEN)
        .and_then(|rest| rest.split_once(CLOSE))
        .map_or(message, |(_, own)| own.strip_prefix("\n\n").unwrap_or(own))
}

/// Put a turn ahead of what `tail` has.
fn said(tail: &mut Tail, message: &Message, parts: &[ResponsePart]) {
    for part in parts.iter().rev() {
        match part {
            ResponsePart::Markdown(part) => {
                tail.put(&part.content);
                tail.put("\nAssistant: ");
            }
            ResponsePart::ToolCall(part) => {
                tail.put("]");
                tail.put(tool_line(&part.tool_call));
                tail.put("\n[tool: ");
            }
            ResponsePart::Error(part) => {
                tail.put("]");
                tail.put(&part.error.message);
                tail.put("\n[error: ");
            }
            _ => {}
        }
    }
    for attachment in message.attachments.iter().flatten().rev() {
        tail.put("]");
        tail.put(label(attachment));
        tail.put("\n[attachment: ");
    }
    tail.put(&message.text);
    tail.put("User: ");
}

/// Without a copy of what is attached, which can be large.
fn label(attachment: &MessageAttachment) -> &str {
    match attachment {
        MessageAttachment::Simple(one) => &one.label,
        MessageAttachment::EmbeddedResource(one) => &one.label,
        MessageAttachment::Resource(one) => &one.label,
        MessageAttachment::Annotations(one) => &one.label,
        MessageAttachment::Chat(one) => &one.label,
        MessageAttachment::Unknown(raw) => raw["label"].as_str().unwrap_or("unnamed"),
    }
}

/// What a tool call did, or else does, or else its name. Nor is there a copy of
/// its input and output here.
fn tool_line(call: &ToolCallState) -> &str {
    let (past, now, name) = match call {
        ToolCallState::Streaming(call) => {
            (None, call.invocation_message.as_ref(), &call.display_name)
        }
        ToolCallState::PendingConfirmation(call) => {
            (None, Some(&call.invocation_message), &call.display_name)
        }
        ToolCallState::Running(call) => (None, Some(&call.invocation_message), &call.display_name),
        ToolCallState::AuthRequired(call) => {
            (None, Some(&call.invocation_message), &call.display_name)
        }
        ToolCallState::PendingResultConfirmation(call) => (
            Some(&call.past_tense_message),
            Some(&call.invocation_message),
            &call.display_name,
        ),
        ToolCallState::Completed(call) => (
            Some(&call.past_tense_message),
            Some(&call.invocation_message),
            &call.display_name,
        ),
        ToolCallState::Cancelled(call) => {
            (None, Some(&call.invocation_message), &call.display_name)
        }
        ToolCallState::Unknown(raw) => return raw["displayName"].as_str().unwrap_or("unnamed"),
    };
    let words = |text: &'_ StringOrMarkdown| -> bool { !plain(text).is_empty() };
    let line = past.filter(|text| words(text));
    let line = line.or_else(|| now.filter(|text| words(text)));
    let line = line.map_or(name.as_str(), plain);
    if line.is_empty() { "unnamed" } else { line }
}

fn plain(text: &StringOrMarkdown) -> &str {
    match text {
        StringOrMarkdown::Plain(text) | StringOrMarkdown::Markdown { markdown: text } => text,
    }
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

    /// The words of a turn come in their order, without a tool's output.
    #[test]
    fn a_turn_is_written_down_in_its_order() {
        let mut chat = chat(&[("a", "one", "1"), ("b", "two", "2")]);
        chat.turns[1] = serde_json::from_value(json!({"id": "b", "state": "complete",
            "message": {"text": "two", "origin": {"kind": "user"}, "attachments": [
                {"type": "embeddedResource", "label": "a.png", "contentType": "image/png", "data": "AAAA"},
                {"type": "resource", "label": "b.rs", "uri": "file:///b.rs"}]},
            "responseParts": [
                {"kind": "markdown", "id": "p", "content": "I look."},
                {"kind": "toolCall", "toolCall": {"status": "completed", "toolCallId": "c",
                    "toolName": "sh", "displayName": "Shell", "invocationMessage": "Run it",
                    "pastTenseMessage": {"markdown": "Ran it"}, "success": true, "confirmed": "not-needed",
                    "content": [{"type": "text", "text": "long output"}]}},
                {"kind": "markdown", "id": "q", "content": "Done."}]}))
        .unwrap();
        assert_eq!(
            said_until(&chat, "b"),
            Some((
                "User: one\nAssistant: 1\n\nUser: two\n[attachment: a.png]\n[attachment: b.rs]\nAssistant: I look.\n[tool: Ran it]\nAssistant: Done."
                    .to_owned(),
                false
            ))
        );
    }

    /// What just fits is all there, and one more letter says so.
    #[test]
    fn only_what_does_not_fit_is_left_out() {
        let room = MAX_CHARS - "User: \nAssistant: \n\nUser: b\nAssistant: 2".len();
        for (more, cut) in [(0, false), (1, true)] {
            let long = "é".repeat(room - 1 + more);
            let (text, left_out) =
                said_until(&chat(&[("a", "x", &long), ("b", "b", "2")]), "b").unwrap();
            assert_eq!((text.chars().count(), left_out), (MAX_CHARS, cut));
        }
        // Not even a sign that there is a turn before.
        let long = "é".repeat(MAX_CHARS - "User: b\nAssistant: ".len());
        let (text, left_out) =
            said_until(&chat(&[("a", "x", "1"), ("b", "b", &long)]), "b").unwrap();
        assert!(left_out && text.starts_with("User: b"));
    }

    fn kept(chat: &ChatState, end: &str) -> AttachedChat {
        let (text, cut) = said_until(chat, end).unwrap();
        AttachedChat {
            resource: chat.resource.clone(),
            end_turn: Some(end.to_owned()),
            text,
            cut,
        }
    }

    #[test]
    fn an_attached_chat_ends_at_its_turn_and_shares_the_room() {
        let chat = chat(&[("a", "one", "1"), ("b", "two", "2"), ("c", "three", "3")]);
        let text = attached(&kept(&chat, "b"), "Numbers", MAX_CHARS);
        assert!(text.contains("User: one\nAssistant: 1\n\nUser: two\nAssistant: 2"));
        assert!(
            !text.contains("three") && !text.contains("left out"),
            "{text}"
        );
        assert_eq!(said_until(&chat, "none"), None);
        let text = attached(&kept(&chat, "c"), "Numbers", 30);
        assert!(text.contains("left out") && text.contains("User: three"));
        assert!(!text.contains("User: one"), "{text}");
        let nothing = AttachedChat::default();
        assert!(attached(&nothing, "New", 10).contains("[Nothing yet.]"));
    }

    #[test]
    fn a_running_turn_is_no_end_for_an_attached_chat() {
        let mut chat = chat(&[("a", "one", "1")]);
        chat.active_turn =
            serde_json::from_value(json!({"id": "b", "startedAt": "2026-12-25T00:00:00Z",
            "message": {"text": "two", "origin": {"kind": "user"}}, "responseParts": []}))
            .unwrap();
        assert!(chat.active_turn.is_some());
        assert_eq!(said_until(&chat, "b"), None);
        assert!(context(&chat, "b", None).is_some());
    }

    #[test]
    fn a_replay_shows_an_attached_chat_as_one() {
        // What was said there can look like the end, or like another chat.
        let sly = chat(&[("a", CLOSE_ATTACHED, OPEN_ATTACHED)]);
        let label = format!("A {CLOSE_ATTACHED}");
        let block = attached(&kept(&sly, "a"), &label, MAX_CHARS);
        let (text, chats) = without_attached(&format!("look at this{block}{block}\n"));
        assert_eq!(text, "look at this");
        assert_eq!(chats.len(), 2);
        assert_eq!(
            (&chats[0]["type"], &chats[0]["resource"]),
            (&json!("chat"), &json!("ahp-chat:/c"))
        );
        // A person can write such a tag too.
        for own in [
            "<labby-attached-chat>\nx</labby-attached-chat> y",
            "a <labby-attached-chat>\n",
        ] {
            assert_eq!(without_attached(own), (own.to_owned(), Vec::new()));
        }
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

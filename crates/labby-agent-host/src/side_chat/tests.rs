//! What a side chat is told of the chat it came from.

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
    let (text, left_out) = said_until(&chat(&[("a", "x", "1"), ("b", "b", &long)]), "b").unwrap();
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

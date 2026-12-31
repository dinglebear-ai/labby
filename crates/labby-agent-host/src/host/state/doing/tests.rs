use serde_json::{Value, json};

use super::*;

fn chat(parts: &Value) -> ChatState {
    serde_json::from_value(json!({
        "resource": "ahp-chat:/c", "title": "", "status": 1,
        "modifiedAt": "2026-12-28T00:00:00Z", "turns": [],
        "activeTurn": {"id": "t1", "startedAt": "2026-12-28T00:00:00Z", "responseParts": parts,
            "message": {"text": "hi", "origin": {"kind": "user"}}},
    }))
    .unwrap()
}

fn doing(parts: Value) -> Option<String> {
    line(&chat(&parts))
}

fn call(status: &str, title: &str, more: &Value) -> Value {
    let mut call = json!({
        "status": status, "toolCallId": title, "toolName": "tool", "displayName": title,
        "invocationMessage": title, "confirmed": "not-needed", "success": true,
        "pastTenseMessage": title,
    });
    let fields = call.as_object_mut().unwrap();
    fields.extend(more.as_object().unwrap().clone());
    json!({"kind": "toolCall", "toolCall": call})
}

fn command(title: &str) -> Option<String> {
    let meta = json!({"_meta": {"toolKind": "terminal"}});
    doing(json!([call("running", title, &meta)]))
}

fn says(line: Option<&str>, parts: Value) {
    assert_eq!(doing(parts.clone()).as_deref(), line, "{parts}");
}

#[test]
fn a_chat_says_what_its_turn_does() {
    let none = json!({});
    let text = json!({"kind": "markdown", "id": "p1", "content": "Hello"});
    let thought = json!({"kind": "reasoning", "id": "p2", "content": "Hm"});
    says(Some("Thinking"), json!([]));
    says(Some("Thinking"), json!([text, thought]));
    says(Some("Writing"), json!([thought, text]));
    let read = call("running", "Read src/main.rs", &none);
    let done = call("completed", "Read src/lib.rs", &none);
    // The last one to start, also when others are over or text came since.
    says(Some("Read src/main.rs"), json!([read, done, text]));
    says(Some("Thinking"), json!([text, done]));
    // A plan runs for the whole turn.
    let plan = call("running", "Plan", &json!({"toolName": "plan"}));
    says(Some("Writing"), json!([plan, text]));
    let mut over = chat(&json!([]));
    over.active_turn = None;
    assert_eq!(line(&over), None);
}

#[test]
fn what_waits_for_a_person_is_nothing_the_chat_does() {
    let none = json!({});
    let asks = call("pending-confirmation", "rm -rf build", &none);
    says(None, json!([asks]));
    let read = call("running", "Read a.txt", &none);
    says(Some("Read a.txt"), json!([read, asks]));
}

#[test]
fn a_command_is_named_as_one() {
    assert_eq!(command("cargo test").unwrap(), "Running cargo test");
    assert_eq!(command("`cargo test`").unwrap(), "Running cargo test");
    assert_eq!(command("Run ls").unwrap(), "Running ls");
}

#[test]
fn a_line_is_short_plain_and_one() {
    let shown = command("\n  cd /tmp\t&&\u{7} ls\n rm x\n").unwrap();
    assert_eq!(shown, "Running cd /tmp && ls…");
    let shown = command("a\u{202e}b\u{1b}[31m").unwrap();
    assert_eq!(shown, "Running ab[31m");
    let shown = command(&"ü".repeat(1 << 20)).unwrap();
    assert_eq!(shown.chars().count(), LONGEST);
    assert!(shown.ends_with('…'));
    // Without a title, the tool's name.
    says(Some("tool"), json!([call("running", " \n", &json!({}))]));
}

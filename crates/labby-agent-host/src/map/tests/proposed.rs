use super::*;

use base64::Engine as _;

fn question(call: Value) -> Value {
    json!({"sessionId": "acp-s1", "toolCall": call, "options": [
        {"optionId": "yes", "name": "Allow", "kind": "allow_once"},
        {"optionId": "no", "name": "Reject", "kind": "reject_once"}]})
}

fn change(path: &str, old: Option<&str>, new: &str) -> Value {
    json!({"type": "diff", "path": path, "oldText": old, "newText": new})
}

fn said(text: &str) -> Value {
    json!({"type": "content", "content": {"type": "text", "text": text}})
}

/// The text a side of an edit refers to.
fn held(side: &Value) -> String {
    let uri = side["content"]["uri"].as_str().unwrap();
    let data = uri
        .strip_prefix("data:text/plain;charset=utf-8;base64,")
        .unwrap();
    let data = base64::engine::general_purpose::STANDARD
        .decode(data)
        .unwrap();
    String::from_utf8(data).unwrap()
}

/// The newest call, which waits for an answer.
fn pending(f: &Fixture) -> Value {
    let call = calls_of(f).pop().unwrap();
    assert_eq!(call["status"], "pending-confirmation", "{call}");
    call
}

#[tokio::test]
async fn a_question_shows_the_changes_that_came_with_it() {
    let mut f = Fixture::new().await;
    f.start_turn("t1").await;
    f.ask(
        7,
        "session/request_permission",
        question(
            json!({"toolCallId": "one", "title": "Edit", "kind": "edit", "content": [
                change("/w/a b.txt", Some("old\nsame\n"), "new é\nsame\nmore\n"),
                change("/w/new.txt", None, "first\n"),
                change("/w/emptied.txt", Some("all\n"), ""),
                {"type": "diff", "newText": "no path"},
            ]}),
        ),
    )
    .await;
    let edits = pending(&f)["edits"]["items"].clone();
    assert_eq!(edits.as_array().map(Vec::len), Some(3), "{edits}");
    for side in ["before", "after"] {
        assert_eq!(edits[0][side]["uri"], "file:///w/a%20b.txt");
        assert_eq!(edits[0][side]["content"]["contentType"], "text/plain");
    }
    assert_eq!(held(&edits[0]["before"]), "old\nsame\n");
    assert_eq!(held(&edits[0]["after"]), "new é\nsame\nmore\n");
    assert_eq!(edits[0]["after"]["content"]["sizeHint"], 17);
    assert!(edits[1].get("before").is_none(), "{edits}");
    assert_eq!(held(&edits[1]["after"]), "first\n");
    assert_eq!(edits[1]["diff"], json!({"added": 1, "removed": 0}));
    assert_eq!(held(&edits[2]["before"]), "all\n");
    assert_eq!(held(&edits[2]["after"]), "");
}

/// The agent need not say again what it told of the call before, also when the
/// question shows as a call of its own.
#[tokio::test]
async fn a_question_shows_the_change_that_the_call_already_had() {
    let mut f = Fixture::new().await;
    f.start_turn("t1").await;
    f.update(
        json!({"sessionUpdate": "tool_call", "toolCallId": "one", "title": "Edit",
        "status": "pending", "content": [change("/w/a.txt", Some("old"), "new")]}),
    )
    .await;
    // An update without content leaves it.
    f.update(json!({"sessionUpdate": "tool_call_update", "toolCallId": "one", "title": "Edit a"}))
        .await;
    let bare = question(json!({"toolCallId": "one"}));
    f.ask(7, "session/request_permission", bare.clone()).await;
    assert_eq!(held(&pending(&f)["edits"]["items"][0]["after"]), "new");
    f.dispatch(command_answer(false)).await;
    f.eventually(|f| f.adapter.calls("respond").len() == 1)
        .await;

    f.ask(8, "session/request_permission", bare).await;
    let apart = pending(&f);
    assert_ne!(apart["toolCallId"], "one");
    assert_eq!(held(&apart["edits"]["items"][0]["before"]), "old");
}

#[tokio::test]
async fn a_question_shows_the_newest_change() {
    let mut f = Fixture::new().await;
    f.start_turn("t1").await;
    for new in ["first", "second"] {
        f.update(
            json!({"sessionUpdate": "tool_call", "toolCallId": "one", "title": "Edit",
            "status": "pending", "content": [change("/w/a.txt", Some("old"), new)]}),
        )
        .await;
    }
    f.ask(
        7,
        "session/request_permission",
        question(
            json!({"toolCallId": "one", "content": [change("/w/a.txt", Some("old"), "third")]}),
        ),
    )
    .await;
    let edits = pending(&f)["edits"]["items"].clone();
    assert_eq!(edits.as_array().map(Vec::len), Some(1));
    assert_eq!(held(&edits[0]["after"]), "third");
}

/// A patch comes as text, as does an agent's reason.
#[tokio::test]
async fn a_question_shows_the_text_that_came_with_it_once() {
    let mut f = Fixture::new().await;
    f.start_turn("t1").await;
    f.ask(
        7,
        "session/request_permission",
        question(
            json!({"toolCallId": "one", "title": "Patch", "rawInput": {"description": "Fix it"},
            "content": [said("--- a\n+++ b\n-x\n+y"), said("Fix it"), said("Patch"), said(" ")]}),
        ),
    )
    .await;
    let call = pending(&f);
    assert_eq!(call["invocationMessage"], "Patch\n\n--- a\n+++ b\n-x\n+y");
    assert!(call.get("edits").is_none(), "{call}");
}

/// Codex can ask about more while a command runs. What that printed so far is
/// not what the question is about.
#[tokio::test]
async fn a_question_does_not_show_what_a_running_call_printed() {
    let mut f = Fixture::new().await;
    f.start_turn("t1").await;
    f.update(
        json!({"sessionUpdate": "tool_call", "toolCallId": "one", "title": "make",
        "status": "in_progress", "content": [said("PRINTED")]}),
    )
    .await;
    f.ask(
        7,
        "session/request_permission",
        question(json!({"toolCallId": "one"})),
    )
    .await;
    let call = pending(&f);
    assert_eq!(call["invocationMessage"], "make");
}

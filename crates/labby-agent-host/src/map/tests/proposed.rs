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

/// A client can put the title above the text, so it is never the text itself.
#[tokio::test]
async fn a_question_without_a_title_has_the_one_of_its_call() {
    let mut f = Fixture::new().await;
    f.start_turn("t1").await;
    f.update(
        json!({"sessionUpdate": "tool_call", "toolCallId": "one", "title": "Patch",
        "status": "pending"}),
    )
    .await;
    let bare = json!({"toolCallId": "one", "content": [said("--- a\n+++ b\n-x\n+y")]});
    f.ask(7, "session/request_permission", question(bare)).await;
    let call = pending(&f);
    assert_eq!(call["confirmationTitle"], "Patch", "{call}");
    assert_eq!(call["invocationMessage"], "Patch\n\n--- a\n+++ b\n-x\n+y");
}

/// Each content list replaces the one before, whether the call's or a question's.
#[tokio::test]
async fn a_question_without_a_change_shows_only_the_last_one_told() {
    let mut f = Fixture::new().await;
    f.start_turn("t1").await;
    for new in ["first", "second"] {
        f.update(
            json!({"sessionUpdate": "tool_call", "toolCallId": "one", "title": "Edit",
            "status": "pending", "content": [change("/w/a.txt", Some("old"), new)]}),
        )
        .await;
    }
    let asked = json!({"toolCallId": "one", "content": [change("/w/a.txt", Some("old"), "third")]});
    for (id, call, shown) in [
        (7, json!({"toolCallId": "one"}), Some("second")),
        (8, asked, Some("third")),
        (9, json!({"toolCallId": "one", "content": []}), None),
    ] {
        f.ask(id, "session/request_permission", question(call))
            .await;
        let call = pending(&f);
        let edits = call["edits"]["items"].as_array();
        assert_eq!(edits.map(Vec::len), shown.map(|_| 1), "{call}");
        assert_eq!(
            edits.map(|edits| held(&edits[0]["after"])).as_deref(),
            shown
        );
        let mut refusal = command_answer(false);
        refusal["toolCallId"] = call["toolCallId"].clone();
        refusal["selectedOptionId"] = call["options"][1]["id"].clone();
        f.dispatch(refusal).await;
        f.eventually(|f| f.adapter.calls("respond").iter().any(|it| it["id"] == id))
            .await;
    }
}

/// What the first question told counts for a second one that tells nothing.
#[tokio::test]
async fn a_second_question_shows_the_change_of_the_first() {
    let mut f = Fixture::new().await;
    f.start_turn("t1").await;
    let first = json!({"toolCallId": "one", "title": "Edit",
        "content": [change("/w/a.txt", Some("old"), "new"), said("Because")]});
    f.ask(7, "session/request_permission", question(first))
        .await;
    f.dispatch(command_answer(false)).await;
    f.eventually(|f| f.adapter.calls("respond").len() == 1)
        .await;
    f.ask(
        8,
        "session/request_permission",
        question(json!({"toolCallId": "one"})),
    )
    .await;
    let call = pending(&f);
    assert_ne!(call["toolCallId"], "one");
    assert_eq!(held(&call["edits"]["items"][0]["after"]), "new");
    assert_eq!(call["invocationMessage"], "Edit\n\nBecause");
}

/// The same for what the command goes on to print while the question is open.
#[tokio::test]
async fn a_next_question_does_not_show_what_was_printed_meanwhile() {
    let mut f = Fixture::new().await;
    f.start_turn("t1").await;
    f.update(
        json!({"sessionUpdate": "tool_call", "toolCallId": "one", "title": "make",
        "status": "in_progress"}),
    )
    .await;
    let bare = question(json!({"toolCallId": "one"}));
    f.ask(7, "session/request_permission", bare.clone()).await;
    f.update(
        json!({"sessionUpdate": "tool_call_update", "toolCallId": "one",
        "content": [said("PRINTED")]}),
    )
    .await;
    f.dispatch(command_answer(true)).await;
    f.eventually(|f| f.adapter.calls("respond").len() == 1)
        .await;
    f.ask(8, "session/request_permission", bare).await;
    assert_eq!(pending(&f)["invocationMessage"], "make");
}

/// The addresses of the edits that the newest question shows.
fn asked_about(f: &Fixture) -> Vec<Value> {
    let edits = pending(f)["edits"]["items"].clone();
    let edits = edits.as_array().unwrap().iter();
    edits.map(|edit| edit["after"]["uri"].clone()).collect()
}

fn asks_about(id: &str, paths: &[&str]) -> Value {
    let changes: Vec<Value> = paths
        .iter()
        .map(|path| change(path, Some("old"), "new"))
        .collect();
    question(json!({"toolCallId": id, "title": "Edit", "content": changes}))
}

/// The session's folder is `/tmp/work`.
#[tokio::test]
async fn a_change_to_a_path_without_a_root_is_in_the_agents_folder() {
    let mut f = Fixture::new().await;
    f.start_turn("t1").await;
    let paths = [
        "a.txt",
        "./src/ü b.rs",
        "../other/../next/c",
        "../../../../d",
        "/w/e",
        "/w/../f",
        "file:///w/g",
    ];
    f.ask(7, "session/request_permission", asks_about("one", &paths))
        .await;
    assert_eq!(
        asked_about(&f),
        [
            "file:///tmp/work/a.txt",
            "file:///tmp/work/src/%C3%BC%20b.rs",
            "file:///tmp/next/c",
            "file:///d",
            "file:///w/e",
            "file:///w/../f",
            "file:///w/g",
        ]
    );
}

#[tokio::test]
async fn a_new_file_without_a_root_is_in_the_agents_folder_live_and_in_old_turns() {
    let mut f = Fixture::new().await;
    let made = json!({"sessionUpdate": "tool_call", "toolCallId": "one", "title": "Write",
        "status": "completed", "content": [change("new.txt", None, "x")]});
    f.start_turn("t1").await;
    f.update(made.clone()).await;
    let edit = calls_of(&f)[0]["content"][0].clone();
    assert_eq!(edit["after"]["uri"], "file:///tmp/work/new.txt");
    assert_eq!(edit["after"]["content"]["uri"], "file:///tmp/work/new.txt");

    let f = Fixture::new().await;
    f.notify(HISTORY_STARTED_METHOD, json!({})).await;
    f.update(text_chunk("user_message_chunk", "write it")).await;
    f.update(made).await;
    f.notify(HISTORY_LOADED_METHOD, json!({})).await;
    let old = serde_json::to_value(f.chat_state().turns).unwrap();
    let edit = &old[0]["responseParts"][0]["toolCall"]["content"][0];
    assert_eq!(edit["after"]["uri"], "file:///tmp/work/new.txt", "{old}");
}

/// A subagent can work in a folder of its own, or of the one that owns it.
#[tokio::test]
async fn a_subagents_change_is_in_the_subagents_folder() {
    let mut f = Fixture::new().await;
    f.start_turn("t1").await;
    let about = |id: &str, parent: &str, cwd: Value| {
        json!({"sessionId": parent, "update": {"sessionUpdate": "subagent_update",
            "sessionId": id, "title": id, "cwd": cwd, "state": {"state": "running"}}})
    };
    for (id, parent, cwd, shown) in [
        ("plain", "acp-s1", Value::Null, "file:///tmp/work/a.txt"),
        (
            "own",
            "acp-s1",
            json!("/srv/tree"),
            "file:///srv/tree/a.txt",
        ),
        ("nested", "own", Value::Null, "file:///srv/tree/a.txt"),
        (
            "below",
            "acp-s1",
            json!("sub"),
            "file:///tmp/work/sub/a.txt",
        ),
    ] {
        f.notify("session/update", about(id, parent, cwd)).await;
        let made = json!({"sessionUpdate": "tool_call", "toolCallId": id, "title": "Write",
            "status": "completed", "content": [change("a.txt", None, "x")]});
        f.notify("session/update", json!({"sessionId": id, "update": made}))
            .await;
        let chats = f
            .host
            .dispatcher()
            .session_state("ahp-session:/s1")
            .unwrap();
        let chat = chats.chats.iter().find(|chat| chat.title == id).unwrap();
        let chat = f.host.dispatcher().chat_state(&chat.resource).unwrap();
        let chat = serde_json::to_string(&chat).unwrap();
        assert!(chat.contains(&format!("\"{shown}\"")), "{id}: {chat}");
    }
}

/// Labby makes the folder of a session that has none.
#[tokio::test]
async fn a_change_in_a_session_without_a_folder_is_in_the_one_made_for_it() {
    let root = tempfile::tempdir().unwrap();
    let mut f = Fixture::build(Store::default()).await;
    f.host.set_session_workspaces(root.path().to_path_buf());
    f.call(
        "createSession",
        json!({"channel": "ahp-session:/s1", "provider": "claude"}),
    )
    .await;
    f.eventually(|f| f.adapter.calls("start").len() == 1).await;
    f.watch().await;
    f.start_turn("t1").await;
    f.ask(7, "session/request_permission", asks_about("one", &["a"]))
        .await;
    let file = root.path().join("7331/a");
    assert_eq!(asked_about(&f), [json!(crate::host::file_uri(&file))]);
}

/// An approval has no place for these, so it names them.
#[tokio::test]
async fn a_question_names_the_content_it_cannot_show() {
    let block = |inner: Value| json!({"type": "content", "content": inner});
    let link = |uri: &str| block(json!({"type": "resource_link", "name": "plan", "uri": uri}));
    let mut f = Fixture::new().await;
    f.start_turn("t1").await;
    f.ask(
        7,
        "session/request_permission",
        question(json!({"toolCallId": "one", "title": "Post", "content": [
            block(json!({"type": "image", "data": "AAAA", "mimeType": "image/png"})),
            said("Because"),
            block(json!({"type": "image"})),
            block(json!({"type": "audio", "data": "AAAA", "mimeType": "audio/wav"})),
            link("https://example.com/plan"),
            link("data:text/html;base64,AAAA"),
            block(json!({"type": "resource_link"})),
            block(json!({"type": "resource", "resource":
                {"uri": "file:///w/b.bin", "blob": "AAAA", "mimeType": "application/zip"}})),
            block(json!({"type": "resource", "resource": {"uri": "file:///w/c", "text": "inline"}})),
            block(json!({"type": "text"})),
            block(json!({"type": "_chart"})),
            {"type": "_map"},
            {},
            {"type": "terminal", "terminalId": "t"},
            {"type": "session", "sessionId": "s"},
        ]})),
    )
    .await;
    assert_eq!(
        pending(&f)["invocationMessage"],
        "Post\n\nBecause\n\ninline\n\nThe agent also sent, which cannot be shown here:\n\
         - An image (image/png)\n\
         - An image\n\
         - A sound (audio/wav)\n\
         - A link (plan, https://example.com/plan)\n\
         - A link (plan, data:text/html;base64)\n\
         - A link\n\
         - A file (file:///w/b.bin, application/zip)\n\
         - A text that could not be read\n\
         - Content of an unknown type (_chart)\n\
         - Content of an unknown type (_map)\n\
         - Content of an unknown type"
    );
}

/// A guess at what is missing would show another change than the agent makes.
#[tokio::test]
async fn a_question_says_which_changes_could_not_be_read() {
    let mut f = Fixture::new().await;
    f.start_turn("t1").await;
    f.ask(
        7,
        "session/request_permission",
        question(json!({"toolCallId": "one", "title": "Edit", "content": [
            {"type": "diff", "oldText": "a", "newText": "no path"},
            {"type": "diff", "path": "/w/a.txt", "oldText": "all"},
            {"type": "diff", "path": "/w/b.txt", "oldText": ["all"], "newText": "new"},
            {"type": "diff", "path": "/w/c.txt", "oldText": null, "newText": "new"},
        ]})),
    )
    .await;
    let call = pending(&f);
    let edits = call["edits"]["items"].as_array().unwrap();
    assert_eq!(edits.len(), 1, "{call}");
    assert_eq!(edits[0]["after"]["uri"], "file:///w/c.txt");
    assert_eq!(
        call["invocationMessage"],
        "Edit\n\nThe agent also sent, which cannot be shown here:\n\
         - A file change that could not be read\n\
         - A file change that could not be read (/w/a.txt)\n\
         - A file change that could not be read (/w/b.txt)"
    );
    assert_eq!(call["confirmationTitle"], "Edit");
}

/// What the call already had counts here too, but not what it gave as output.
#[tokio::test]
async fn a_question_names_what_its_call_had_but_not_its_output() {
    let image = json!({"type": "content", "content": {"type": "image", "data": "AAAA", "mimeType": "image/png"}});
    for (status, message) in [
        (
            "pending",
            "Post\n\nThe agent also sent, which cannot be shown here:\n- An image (image/png)",
        ),
        ("in_progress", "Post"),
    ] {
        let mut f = Fixture::new().await;
        f.start_turn("t1").await;
        f.update(
            json!({"sessionUpdate": "tool_call", "toolCallId": "one", "title": "Post",
            "status": status, "content": [image]}),
        )
        .await;
        let bare = question(json!({"toolCallId": "one"}));
        f.ask(7, "session/request_permission", bare).await;
        assert_eq!(pending(&f)["invocationMessage"], message);
    }
}

#[test]
fn a_result_says_which_changes_could_not_be_read() {
    let blocks = super::super::turns::content_blocks(&json!({"content": [
        {"type": "diff", "path": "/w/a.txt", "oldText": "all"},
        {"type": "diff", "newText": "no path"},
        change("/w/new.txt", None, "first\n"),
    ]}));
    assert_eq!(
        blocks[..2],
        [
            json!({"type": "text", "text": "A file change that could not be read (/w/a.txt)"}),
            json!({"type": "text", "text": "A file change that could not be read"}),
        ]
    );
    assert_eq!(blocks[2]["type"], "fileEdit");
}

/// The note on a change is not what the tool said, so it takes no output's place.
#[tokio::test]
async fn a_result_with_an_unreadable_change_keeps_what_the_tool_said() {
    let note = json!({"type": "text", "text": "A file change that could not be read (/w/a.txt)"});
    let said = json!({"type": "text", "text": "disk full"});
    let printed =
        json!({"_meta": {"terminal_output": {"terminal_id": "one", "data": "disk full"}}});
    for (more, content, error) in [
        (json!({}), json!([note]), "The tool failed"),
        (
            json!({"rawOutput": "disk full"}),
            json!([said, note]),
            "disk full",
        ),
        (printed, json!([note, said]), "disk full"),
    ] {
        let mut f = Fixture::new().await;
        f.start_turn("t1").await;
        let mut update = json!({"sessionUpdate": "tool_call", "toolCallId": "one", "title": "Edit",
            "status": "failed", "content": [{"type": "diff", "path": "/w/a.txt", "oldText": "all"}]});
        update
            .as_object_mut()
            .unwrap()
            .extend(more.as_object().unwrap().clone());
        f.update(update).await;
        let call = calls_of(&f).pop().unwrap();
        assert_eq!(call["content"], content, "{call}");
        assert_eq!(call["error"]["message"], error, "{call}");
    }
}

/// Text outside a content entry shows nowhere else, and each name has one line.
#[tokio::test]
async fn a_question_names_oddly_sent_content_too() {
    let link = |name: &str, uri: &str| {
        json!({"type": "content", "content":
            {"type": "resource_link", "name": name, "uri": uri}})
    };
    let mut f = Fixture::new().await;
    f.start_turn("t1").await;
    f.ask(
        7,
        "session/request_permission",
        question(json!({"toolCallId": "one", "title": "Post", "content": [
            {"type": "text", "text": "bare"},
            {"type": "resource", "resource": {"uri": "file:///w/c", "text": "bare"}},
            link("a\n- b", "https://example.com/a,b"),
            link(" ", "DATA:text/html;base64,AAAA"),
        ]})),
    )
    .await;
    assert_eq!(
        pending(&f)["invocationMessage"],
        "Post\n\nThe agent also sent, which cannot be shown here:\n\
         - A text that could not be read\n\
         - A file (file:///w/c)\n\
         - A link (a - b, https://example.com/a,b)\n\
         - A link (DATA:text/html;base64)"
    );
}

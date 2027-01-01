//! A message that attaches another chat: the whole host with one scripted agent,
//! and what that is told.

use std::collections::BTreeMap;
use std::sync::Arc;

use serde_json::{Value, json};

use super::conformance_tests::{
    CustomAgent, FlakySealer, MOCK_AGENT, connect_over, create_folderless, eventually, open_chat,
    scripted_agent,
};
use crate::store::SqliteSessionStore;
use crate::{SessionId, SessionStore as _};

const SESSION: &str = CustomAgent::SESSION;
const TWO: &str = "ahp-chat:/two";

/// An agent that says one thing, after asking whether it may if `asks`.
fn profile(asks: bool) -> Value {
    let mut profile = json!({
        "initialize": {"protocolVersion": 1, "agentCapabilities": {"loadSession": true}},
        "prompt_notifications": [{"method": "session/update", "params": {"update": {
            "sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": "All done."}}}}],
    });
    if asks {
        profile["prompt_requests"] = json!([{"method": "session/request_permission", "params": {
            "toolCall": {"toolCallId": "c1", "title": "Run it", "kind": "execute", "status": "pending"},
            "options": [{"optionId": "yes", "name": "Allow", "kind": "allow_once"}]}}]);
    }
    profile
}

/// A session with a second chat.
async fn two_chats(asks: bool) -> CustomAgent {
    let mut agent = CustomAgent::start_v1(MOCK_AGENT, profile(asks), json!({})).await;
    let made = agent
        .call(
            "createChat",
            json!({"channel": SESSION, "chat": TWO, "title": "Second"}),
        )
        .await;
    assert!(made.get("error").is_none(), "{made}");
    agent
}

fn message(text: &str, attached: Value) -> Value {
    json!({"text": text, "origin": {"kind": "user"}, "attachments": attached})
}

fn turn(id: &str, message: Value) -> Value {
    json!({"type": "chat/turnStarted", "turnId": id, "startedAt": "2026-12-28T00:00:00Z", "message": message})
}

fn queued(id: &str, message: Value) -> Value {
    json!({"type": "chat/pendingMessageSet", "kind": "queued", "id": id, "message": message})
}

fn chat(resource: &str, end: Option<&str>) -> Value {
    let mut chat = json!({"type": "chat", "label": "Other", "resource": resource});
    if let Some(end) = end {
        chat["endTurn"] = json!(end);
    }
    chat
}

fn state(agent: &CustomAgent, chat: &str) -> Value {
    serde_json::to_value(agent.dispatcher.chat_state(chat).unwrap()).unwrap()
}

async fn ended(agent: &CustomAgent, chat: &str, count: usize) {
    eventually(|| {
        let state = state(agent, chat);
        state["activeTurn"].is_null() && state["turns"].as_array().unwrap().len() == count
    })
    .await;
}

/// Wait for the agent's question in `chat`, and allow it.
async fn allow(agent: &mut CustomAgent, chat: &str) {
    let asks = || {
        let state = state(agent, chat);
        let turn = state["activeTurn"]["id"].as_str()?.to_owned();
        state
            .to_string()
            .contains("pending-confirmation")
            .then_some(turn)
    };
    eventually(|| asks().is_some()).await;
    let yes = json!({"type": "chat/toolCallConfirmed", "turnId": asks().unwrap(), "toolCallId": "c1",
        "approved": true, "confirmed": "user-action", "selectedOptionId": "yes"});
    assert_eq!(agent.dispatch(chat, yes).await, None);
}

/// The texts of the last prompt the agent was sent.
fn last_prompt(agent: &CustomAgent) -> Vec<String> {
    let prompts = agent.sent("session/prompt");
    let blocks = prompts.last().unwrap()["prompt"]
        .as_array()
        .unwrap()
        .clone();
    blocks
        .iter()
        .map(|block| block["text"].as_str().unwrap().to_owned())
        .collect()
}

#[tokio::test]
async fn the_agent_reads_what_was_said_in_an_attached_chat() {
    let mut agent = two_chats(false).await;
    let one = agent.chat.clone();
    for (count, id, text) in [(1, "t1", "first words"), (2, "t2", "second words")] {
        assert_eq!(
            agent
                .dispatch(&one, turn(id, message(text, json!([]))))
                .await,
            None
        );
        ended(&agent, &one, count).await;
    }

    // All of it, up to the last turn, which the message then names.
    let asks = turn("u1", message("what was that?", json!([chat(&one, None)])));
    assert_eq!(agent.dispatch(TWO, asks).await, None);
    ended(&agent, TWO, 1).await;
    let sent = last_prompt(&agent);
    assert_eq!((sent.len(), sent[0].as_str()), (2, "what was that?"));
    assert!(
        sent[1].contains("User: first words\nAssistant: All done."),
        "{}",
        sent[1]
    );
    assert!(sent[1].contains("second words") && sent[1].contains("earlier conversation"));
    let shown = &state(&agent, TWO)["turns"][0]["message"]["attachments"][0];
    assert_eq!(
        (&shown["endTurn"], &shown["label"]),
        (&json!("t2"), &json!("Other"))
    );

    // Up to the turn a client names, and once however often it is attached.
    let twice = json!([chat(&one, Some("t1")), chat(&one, Some("t1"))]);
    assert_eq!(
        agent
            .dispatch(TWO, turn("u2", message("and this?", twice)))
            .await,
        None
    );
    ended(&agent, TWO, 2).await;
    let sent = last_prompt(&agent);
    assert_eq!(sent.len(), 2);
    assert!(
        sent[1].contains("first words") && !sent[1].contains("second words"),
        "{}",
        sent[1]
    );

    // What that chat attached is only named, and not told again.
    let asks = turn("t3", message("back again", json!([chat(TWO, None)])));
    assert_eq!(agent.dispatch(&one, asks).await, None);
    ended(&agent, &one, 3).await;
    let sent = last_prompt(&agent);
    assert!(
        sent[1].contains("User: what was that?\n[attachment: Other]"),
        "{}",
        sent[1]
    );
    assert!(!sent[1].contains("first words"), "{}", sent[1]);
}

#[tokio::test]
async fn an_empty_chat_can_be_attached_and_an_unknown_turn_cannot() {
    let mut agent = two_chats(true).await;
    let one = agent.chat.clone();
    let asks = turn("t1", message("anything?", json!([chat(TWO, None)])));
    assert_eq!(agent.dispatch(&one, asks).await, None);
    allow(&mut agent, &one).await;
    ended(&agent, &one, 1).await;
    assert!(last_prompt(&agent)[1].contains("[Nothing yet.]"));
    let shown = &state(&agent, &one)["turns"][0]["message"]["attachments"][0];
    assert!(shown.get("endTurn").is_none(), "{shown}");

    assert_eq!(
        agent
            .dispatch(&one, turn("t2", message("go", json!([]))))
            .await,
        None
    );
    for (attached, why) in [
        (chat(&one, Some("t9")), "has no turn t9"),
        (chat(&one, Some("t2")), "has not ended"),
        (
            chat("ahp-chat:/none", None),
            "there is no chat ahp-chat:/none",
        ),
        (chat(SESSION, None), "there is no chat"),
    ] {
        for action in [
            turn("u1", message("see", json!([attached.clone()]))),
            queued("q1", message("see", json!([attached.clone()]))),
        ] {
            let refused = agent.dispatch(TWO, action).await;
            assert!(
                refused.as_ref().is_some_and(|said| said.contains(why)),
                "{refused:?}"
            );
        }
    }
    let two = state(&agent, TWO);
    assert_eq!(
        (&two["turns"], &two["queuedMessages"]),
        (&json!([]), &Value::Null)
    );
}

/// What a message attaches is settled when it is accepted, whatever becomes of
/// that chat until the message goes out.
#[tokio::test]
async fn a_queued_message_keeps_the_chat_as_it_was() {
    let mut agent = two_chats(true).await;
    let one = agent.chat.clone();
    assert_eq!(
        agent
            .dispatch(TWO, turn("u1", message("first words", json!([]))))
            .await,
        None
    );
    allow(&mut agent, TWO).await;
    ended(&agent, TWO, 1).await;
    assert_eq!(
        agent
            .dispatch(&one, turn("t1", message("go", json!([]))))
            .await,
        None
    );
    let waits = queued("q1", message("see", json!([chat(TWO, None)])));
    assert_eq!(agent.dispatch(&one, waits).await, None);
    let shown = state(&agent, &one)["queuedMessages"][0]["message"].clone();
    assert_eq!(shown["attachments"][0]["endTurn"], "u1", "{shown}");

    // As when its agent goes on, which this one cannot while it asks.
    for later in [
        turn("u2", message("later words", json!([]))),
        json!({"type": "chat/turnComplete", "turnId": "u2", "duration": 1}),
    ] {
        let later = serde_json::from_value(later).unwrap();
        agent.dispatcher.dispatch(TWO, later).unwrap();
    }
    ended(&agent, TWO, 2).await;
    let gone = agent.call("disposeChat", json!({"channel": TWO})).await;
    assert!(gone.get("error").is_none(), "{gone}");
    // This agent can take the end of that chat for that of its turn here.
    let stop = json!({"type": "chat/turnCancelled", "turnId": "t1", "duration": 1});
    drop(agent.dispatch(&one, stop).await);
    ended(&agent, &one, 1).await;
    // The queue waits then until a client goes on, here with other words.
    let mut again = shown;
    again["text"] = json!("see this");
    assert_eq!(agent.dispatch(&one, queued("q1", again)).await, None);
    allow(&mut agent, &one).await;
    ended(&agent, &one, 2).await;
    let sent = last_prompt(&agent);
    assert_eq!(sent[0], "see this");
    assert!(
        sent[1].contains("first words") && !sent[1].contains("later words"),
        "{}",
        sent[1]
    );
}

#[tokio::test]
async fn a_new_chat_can_begin_with_another_one_attached() {
    let mut agent = CustomAgent::start_v1(MOCK_AGENT, profile(false), json!({})).await;
    let one = agent.chat.clone();
    assert_eq!(
        agent
            .dispatch(&one, turn("t1", message("first words", json!([]))))
            .await,
        None
    );
    ended(&agent, &one, 1).await;
    let new = |end| json!({"channel": SESSION, "chat": TWO, "initialMessage": message("go on", json!([chat(&one, end)]))});
    let refused = agent.call("createChat", new(Some("t9"))).await;
    assert_eq!(refused["error"]["code"], -32602, "{refused}");
    let made = agent.call("createChat", new(None)).await;
    assert!(made.get("error").is_none(), "{made}");
    ended(&agent, TWO, 1).await;
    assert!(last_prompt(&agent)[1].contains("first words"));
    let shown = &state(&agent, TWO)["turns"][0]["message"]["attachments"][0];
    assert_eq!(shown["endTurn"], "t1");
}

/// A restarted host reads the chat again and gives its turns other ids.
#[tokio::test]
async fn a_waiting_message_has_its_attached_chat_after_a_restart() {
    let dir = tempfile::tempdir().unwrap();
    let store = SqliteSessionStore::memory()
        .unwrap()
        .with_sealer(Arc::new(FlakySealer(Arc::default())));
    let agent = |asks| {
        let (spec, _) = scripted_agent(dir.path(), MOCK_AGENT, &profile(asks));
        BTreeMap::from([("helper".to_owned(), spec)])
    };
    let mut first = connect_over(dir.path(), store.clone(), agent(true), "helper").await;
    create_folderless(&mut first, json!({})).await;
    open_chat(&mut first).await;
    let one = first.chat.clone();
    assert_eq!(
        first
            .dispatch(&one, turn("t1", message("first words", json!([]))))
            .await,
        None
    );
    allow(&mut first, &one).await;
    ended(&first, &one, 1).await;
    assert_eq!(
        first
            .dispatch(&one, turn("t2", message("go", json!([]))))
            .await,
        None
    );
    let waits = queued("q1", message("see", json!([chat(&one, None)])));
    assert_eq!(first.dispatch(&one, waits).await, None);
    let id = SessionId::new("e2e");
    let mut kept = Vec::new();
    for _ in 0..200 {
        kept = store.get_extras(&id).await.unwrap().waiting.attached;
        if !kept.is_empty() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    assert_eq!(kept.len(), 1);
    first.runtime.shutdown().await;

    let mut again = connect_over(dir.path(), store.clone(), agent(false), "helper").await;
    open_chat(&mut again).await;
    let shown = state(&again, &one);
    assert_eq!(
        shown["queuedMessages"][0]["message"]["attachments"][0]["endTurn"], "t1",
        "{shown}"
    );
    assert_eq!(
        again
            .dispatch(&one, turn("t3", message("on", json!([]))))
            .await,
        None
    );
    eventually(|| last_prompt(&again)[0] == "see").await;
    assert!(last_prompt(&again)[1].contains("first words"));
    // Nothing needs it once another turn has come.
    // Its prompt can be seen before its turn is over, so go by the turn itself.
    eventually(|| state(&again, &one)["activeTurn"].is_null()).await;
    assert_eq!(
        again
            .dispatch(&one, turn("t4", message("on", json!([]))))
            .await,
        None
    );
    for _ in 0..200 {
        kept = store.get_extras(&id).await.unwrap().waiting.attached;
        if kept.is_empty() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    assert_eq!(kept.len(), 0);
}

/// One long chat, named again and again, is one chat.
#[tokio::test]
async fn a_message_has_each_attached_chat_once_and_not_too_many() {
    let mut agent = two_chats(false).await;
    let one = agent.chat.clone();
    let long = format!("the start {}", "x".repeat(60_000));
    assert_eq!(
        agent
            .dispatch(&one, turn("t1", message(&long, json!([]))))
            .await,
        None
    );
    ended(&agent, &one, 1).await;
    let twice = json!([chat(&one, None), chat(&one, Some("t1"))]);
    assert_eq!(
        agent.dispatch(TWO, turn("u1", message("see", twice))).await,
        None
    );
    ended(&agent, TWO, 1).await;
    let sent = last_prompt(&agent);
    assert_eq!(sent.len(), 2);
    assert!(
        sent[1].contains("the start"),
        "it shares its room with itself"
    );

    let many = |count: usize| json!(vec![chat(&one, None); count]);
    for action in [
        turn("u2", message("see", many(17))),
        queued("q1", message("see", many(17))),
    ] {
        let refused = agent.dispatch(TWO, action).await;
        let refused = refused.expect("too many");
        assert!(refused.contains("at most 16 chats"), "{refused}");
    }
    assert_eq!(
        agent
            .dispatch(TWO, turn("u2", message("see", many(16))))
            .await,
        None
    );
}

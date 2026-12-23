//! Going back to an earlier point of a session with an ACP v2 agent, asked for
//! by a client or done by the agent.

use serde_json::{Value, json};

use super::conformance_tests::{CustomAgent, eventually};

const MOCK_V2_AGENT: &str = include_str!("mock_acp_v2_agent.py");

fn user(id: &str) -> Value {
    json!(["update", {"sessionUpdate": "user_message", "messageId": id,
        "content": [{"type": "text", "text": id}]}])
}

fn says(id: &str) -> Value {
    json!(["update", {"sessionUpdate": "agent_message_chunk", "messageId": id,
        "content": {"type": "text", "text": id}}])
}

fn cursor(id: &str, message: &str) -> Value {
    json!(["update", {"sessionUpdate": "cursor_update", "cursorId": id,
        "capabilities": {"rewind": {}},
        "anchor": {"type": "user_message", "messageId": message, "position": "before"}}])
}

fn state(state: &str) -> Value {
    json!(["update", {"sessionUpdate": "state_update", "state": state, "stopReason": "end_turn"}])
}

fn rewound(cursor: &str) -> Value {
    json!(["update", {"sessionUpdate": "session_rewound", "cursorId": cursor}])
}

/// What the agent does for prompt `n`: takes it, offers to go back to before
/// it, does `more` and answers.
fn exchange(n: usize, more: &[Value]) -> Value {
    let (asked, said) = (format!("u{n}"), format!("m{n}"));
    let mut steps = vec![
        json!(["answer", asked]),
        state("running"),
        user(&asked),
        cursor(&format!("c{n}"), &asked),
        says(&said),
    ];
    steps.extend_from_slice(more);
    steps.push(state("idle"));
    json!(steps)
}

fn exchanges(count: usize) -> Value {
    (1..=count).map(|n| exchange(n, &[])).collect()
}

fn turn(id: &str) -> Value {
    json!({"type": "chat/turnStarted", "turnId": id, "startedAt": "2026-12-23T00:00:00Z",
        "message": {"text": id, "origin": {"kind": "user"}}})
}

fn cut(kept: Option<&str>) -> Value {
    match kept {
        Some(kept) => json!({"type": "chat/truncated", "turnId": kept}),
        None => json!({"type": "chat/truncated"}),
    }
}

async fn act(agent: &mut CustomAgent, action: Value) -> Option<String> {
    let chat = agent.chat.clone();
    agent.dispatch(&chat, action).await
}

fn shown(agent: &CustomAgent) -> Vec<String> {
    let state = agent.dispatcher.chat_state(&agent.chat).unwrap();
    let active = state.active_turn.map(|turn| format!("{}…", turn.id));
    let ended = state.turns.into_iter().map(|turn| turn.id);
    ended.chain(active).collect()
}

fn meta(agent: &CustomAgent, key: &str) -> Value {
    let state = agent.dispatcher.session_state(CustomAgent::SESSION);
    state
        .and_then(|state| state.meta?.get(key).cloned())
        .unwrap_or_default()
}

/// Each listed cursor with the `chat/truncated` that uses it.
fn offered(agent: &CustomAgent) -> Vec<(String, Value)> {
    let listed = meta(agent, "acpCursors");
    listed
        .as_array()
        .into_iter()
        .flatten()
        .map(|cursor| {
            let id = cursor["cursorId"].as_str().unwrap().to_owned();
            (id, cursor["truncate"].clone())
        })
        .collect()
}

/// An agent that has answered the turns `t1` to `t<count>`.
async fn after(count: usize, profile: Value) -> CustomAgent {
    let mut agent = CustomAgent::start_as(MOCK_V2_AGENT, profile, true).await;
    for n in 1..=count {
        assert_eq!(act(&mut agent, turn(&format!("t{n}"))).await, None);
        eventually(|| {
            let shown = shown(&agent);
            shown.len() == n && !shown[n - 1].ends_with('…')
        })
        .await;
    }
    agent
}

#[tokio::test]
async fn a_cut_chat_takes_its_agent_back() {
    let profile = json!({
        "prompts": exchanges(4),
        "on": {"session/rewind": {"steps": [rewound("c2")]}},
    });
    let mut agent = after(3, profile).await;
    assert_eq!(
        agent.sent("initialize")[0]["capabilities"]["session"]["rewind"],
        json!({})
    );
    assert_eq!(
        offered(&agent),
        [
            ("c1".to_owned(), json!({})),
            ("c2".to_owned(), json!({"turnId": "t1"})),
            ("c3".to_owned(), json!({"turnId": "t2"})),
        ]
    );
    assert_eq!(act(&mut agent, cut(Some("t1"))).await, None);
    // The new version of the message goes out behind it, with no wait here.
    assert_eq!(act(&mut agent, turn("t2b")).await, None);
    eventually(|| shown(&agent) == ["t1", "t2b"]).await;
    assert_eq!(
        agent.sent("session/rewind"),
        [json!({"sessionId": "s-1", "cursorId": "c2"})]
    );
    assert_eq!(agent.sent("session/prompt").len(), 4);
    assert_eq!(
        offered(&agent),
        [
            ("c1".to_owned(), json!({})),
            ("c4".to_owned(), json!({"turnId": "t1"})),
        ]
    );
}

#[tokio::test]
async fn a_whole_chat_can_be_cut() {
    let profile = json!({
        "prompts": exchanges(2),
        "on": {"session/rewind": {"steps": [rewound("c1")]}},
    });
    let mut agent = after(2, profile).await;
    assert_eq!(act(&mut agent, cut(None)).await, None);
    eventually(|| offered(&agent).is_empty()).await;
    assert_eq!(shown(&agent), Vec::<String>::new());
    assert_eq!(meta(&agent, "acpCursors"), Value::Null);
}

#[tokio::test]
async fn a_cut_the_agent_refuses_is_undone() {
    let profile = json!({
        "prompts": exchanges(3),
        "on": {"session/rewind": {"steps": [["sleep", 0.5]], "error": {"code": -32602, "message": "compacted since"}}},
    });
    let mut agent = after(3, profile).await;
    let before = agent.dispatcher.chat_state(&agent.chat).unwrap().turns;
    assert_eq!(act(&mut agent, cut(Some("t1"))).await, None);
    act(&mut agent, turn("t4")).await;
    eventually(|| shown(&agent) == ["t1", "t2", "t3", "t4"]).await;
    let turns = agent.dispatcher.chat_state(&agent.chat).unwrap().turns;
    assert_eq!(turns[..3], before);
    let unsent = serde_json::to_value(&turns[3]).unwrap();
    assert_eq!(unsent["state"], "error");
    assert!(unsent.to_string().contains("compacted since"), "{unsent}");
    assert_eq!(agent.sent("session/prompt").len(), 3);
    assert_eq!(meta(&agent, "acp")["method"], "chat/truncated");
    assert_eq!(offered(&agent).len(), 3);
    // It can be tried again.
    assert_eq!(act(&mut agent, cut(Some("t2"))).await, None);
    eventually(|| agent.sent("session/rewind").len() == 2).await;
}

#[tokio::test]
async fn an_agent_that_dies_on_the_way_back_gets_its_turns_back() {
    let profile = json!({
        "prompts": exchanges(2),
        "on": {"session/rewind": {"steps": [["exit"]]}},
    });
    let mut agent = after(2, profile).await;
    assert_eq!(act(&mut agent, cut(Some("t1"))).await, None);
    eventually(|| meta(&agent, "acp")["method"] == "chat/truncated" || shown(&agent).len() == 2)
        .await;
    assert_eq!(shown(&agent), ["t1", "t2"]);
}

#[tokio::test]
async fn a_cut_goes_only_where_the_agent_offers_one() {
    let waits = [json!(["wait_for", "session/cancel"])];
    let profile = json!({"prompts": [exchange(1, &[]), exchange(2, &[]), exchange(3, &waits)]});
    let mut agent = after(2, profile).await;
    for kept in ["t2", "none"] {
        let refused = act(&mut agent, cut(Some(kept))).await.unwrap();
        assert!(refused.contains("cannot go back"), "{refused}");
    }
    act(&mut agent, turn("t3")).await;
    let refused = act(&mut agent, cut(Some("t1"))).await.unwrap();
    assert!(refused.contains("stop it first"), "{refused}");
    assert_eq!(shown(&agent), ["t1", "t2", "t3…"]);
    assert_eq!(agent.sent("session/rewind"), Vec::<Value>::new());
}

/// The agent takes a stopped prompt all the same, and its message can come
/// after the turn has ended here.
#[tokio::test]
async fn a_turn_stopped_early_can_be_cut_too() {
    let late = json!([
        state("running"),
        ["wait_for", "session/cancel"],
        user("u2"),
        cursor("c2", "u2"),
        ["answer", "u2"],
        state("idle"),
    ]);
    let profile = json!({
        "prompts": [exchange(1, &[]), late],
        "on": {"session/rewind": {"steps": [rewound("c2")]}},
    });
    let mut agent = after(1, profile).await;
    act(&mut agent, turn("t2")).await;
    act(
        &mut agent,
        json!({"type": "chat/turnCancelled", "turnId": "t2", "duration": 1}),
    )
    .await;
    eventually(|| offered(&agent).len() == 2).await;
    assert_eq!(act(&mut agent, cut(Some("t1"))).await, None);
    eventually(|| offered(&agent).len() == 1).await;
    assert_eq!(shown(&agent), ["t1"]);
}

#[tokio::test]
async fn an_agent_that_goes_back_by_itself_cuts_the_chat() {
    let undo = [state("idle"), rewound("c2")];
    let profile = json!({"prompts": [exchange(1, &[]), exchange(2, &[]), exchange(3, &undo)]});
    let mut agent = after(2, profile).await;
    act(&mut agent, turn("t3")).await;
    eventually(|| shown(&agent) == ["t1"]).await;
    eventually(|| offered(&agent).len() == 1).await;
    // Nothing of the removed turn keeps the chat from going on.
    assert_eq!(act(&mut agent, turn("t4")).await, None);
    eventually(|| agent.sent("session/prompt").len() == 4).await;
}

#[tokio::test]
async fn going_back_to_inside_a_turn_keeps_it_and_says_so() {
    let inside = json!(["update", {"sessionUpdate": "cursor_update", "cursorId": "in",
        "capabilities": {"fork": {}},
        "anchor": {"type": "agent_message", "messageId": "m1", "position": "before"}}]);
    let undo = [state("idle"), rewound("in")];
    let profile = json!({"prompts": [exchange(1, &[inside]), exchange(2, &undo)]});
    let mut agent = after(1, profile).await;
    act(&mut agent, turn("t2")).await;
    eventually(|| shown(&agent).len() == 2 && shown(&agent)[1].starts_with("notice")).await;
    assert_eq!(shown(&agent)[0], "t1");
}

/// A restarted agent tells its history again, in turns the chat does not show.
#[tokio::test]
async fn a_restarted_agent_goes_back_to_the_turns_the_chat_shows() {
    let profile = json!({
        "prompts": [exchange(1, &[]), exchange(2, &[]), [["exit"]]],
        "resumed": [
            user("u1"), cursor("c1", "u1"), says("m1"),
            user("u2"), cursor("c2", "u2"), says("m2"),
            ["update", {"sessionUpdate": "replay_complete"}],
        ],
        "on": {"session/rewind": {"steps": [rewound("c2")]}},
    });
    let mut agent = after(2, profile).await;
    act(&mut agent, turn("t3")).await;
    eventually(|| shown(&agent) == ["t1", "t2", "t3"]).await;
    assert_eq!(act(&mut agent, cut(Some("t1"))).await, None);
    eventually(|| offered(&agent) == [("c1".to_owned(), json!({}))]).await;
    assert_eq!(shown(&agent), ["t1"]);
    assert_eq!(agent.sent("session/rewind").len(), 1);
}

/// Only ACP v2 has the method.
#[tokio::test]
async fn a_v1_agents_cursor_offers_no_cut() {
    let update = |id: &str, body: Value| {
        let mut update = body;
        update["messageId"] = json!(id);
        update
    };
    let profile = json!({
        "initialize": {"protocolVersion": 1, "agentCapabilities": {"loadSession": true}},
        "on": {"session/new": {"result": {"sessionId": "s-1"}}, "session/prompt": {
            "updates": [
                update("u1", json!({"sessionUpdate": "user_message_chunk",
                    "content": {"type": "text", "text": "hi"}})),
                cursor("c1", "u1")[1].clone(),
            ],
            "result": {"stopReason": "end_turn"},
        }},
    });
    let mut agent =
        CustomAgent::start_as(super::conformance_tests::MOCK_AGENT, profile, false).await;
    act(&mut agent, turn("t1")).await;
    eventually(|| shown(&agent) == ["t1"] && offered(&agent).len() == 1).await;
    assert_eq!(offered(&agent)[0].1, Value::Null);
    let refused = act(&mut agent, cut(None)).await.unwrap();
    assert!(refused.contains("cannot go back"), "{refused}");
}

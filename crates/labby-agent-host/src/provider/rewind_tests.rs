//! Going back to an earlier point of a session with an ACP v2 agent, asked for
//! by a client or done by the agent.

use std::time::Duration;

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

/// Files that a test and its agent tell each other things with.
struct Signals(tempfile::TempDir);

impl Signals {
    fn new() -> Self {
        Self(tempfile::tempdir().unwrap())
    }

    fn path(&self, name: &str) -> String {
        self.0.path().join(name).to_string_lossy().into_owned()
    }

    /// The step that waits for [`Self::give`].
    fn wait(&self, name: &str) -> Value {
        json!(["wait_file", self.path(name)])
    }

    fn give(&self, name: &str) {
        std::fs::write(self.path(name), "").unwrap();
    }
}

fn text_of(turn: &impl serde::Serialize) -> String {
    serde_json::to_value(turn).unwrap().to_string()
}

fn turn_text(agent: &CustomAgent, id: &str) -> String {
    let state = agent.dispatcher.chat_state(&agent.chat).unwrap();
    let ended = state.turns.iter().find(|turn| turn.id == id).map(text_of);
    let open = state.active_turn.as_ref().filter(|turn| turn.id == id);
    ended.or_else(|| open.map(text_of)).unwrap_or_default()
}

/// An agent that has answered the turns `t1` to `t<count>`.
async fn after(count: usize, profile: Value) -> CustomAgent {
    let agent = CustomAgent::start_as(MOCK_V2_AGENT, profile, true).await;
    answered(agent, count).await
}

async fn answered(mut agent: CustomAgent, count: usize) -> CustomAgent {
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
    let go = Signals::new();
    let profile = json!({
        "prompts": exchanges(4),
        "on": {"session/rewind": {"steps": [go.wait("go"), rewound("c2")]}},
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
    // The new version of the message waits here until the agent has gone back.
    assert_eq!(act(&mut agent, turn("t2b")).await, None);
    eventually(|| shown(&agent) == ["t1", "t2b…"]).await;
    assert_eq!(agent.sent("session/prompt").len(), 3);
    go.give("go");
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
    let go = Signals::new();
    let profile = json!({
        "prompts": exchanges(3),
        "on": {"session/rewind": {"steps": [go.wait("go")], "error": {"code": -32602, "message": "compacted since"}}},
    });
    let mut agent = after(3, profile).await;
    let before = agent.dispatcher.chat_state(&agent.chat).unwrap().turns;
    assert_eq!(act(&mut agent, cut(Some("t1"))).await, None);
    act(&mut agent, turn("t4")).await;
    assert_eq!(shown(&agent), ["t1", "t4…"]);
    go.give("go");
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
    for waiting in [false, true] {
        let go = Signals::new();
        let profile = json!({
            "prompts": exchanges(2),
            "on": {"session/rewind": {"steps": [go.wait("go"), ["exit"]]}},
        });
        let mut agent = after(2, profile).await;
        assert_eq!(act(&mut agent, cut(Some("t1"))).await, None);
        assert_eq!(shown(&agent), ["t1"]);
        if waiting {
            assert_eq!(act(&mut agent, turn("t3")).await, None);
        }
        go.give("go");
        eventually(|| shown(&agent).len() >= 2 && !shown(&agent)[1].ends_with('…')).await;
        eventually(|| !meta(&agent, "acp").is_null()).await;
        if waiting {
            eventually(|| shown(&agent) == ["t1", "t2", "t3"]).await;
            assert!(turn_text(&agent, "t3").contains("\"error\""));
            assert_eq!(agent.sent("session/prompt").len(), 2);
        } else {
            assert_eq!(shown(&agent), ["t1", "t2"]);
        }
    }
}

/// A message for the cut chat must not go out with the whole history, also
/// when the agent could not even be started to go back.
#[tokio::test]
async fn a_message_for_a_cut_that_failed_is_not_sent() {
    let go = Signals::new();
    let first = json!(["once", go.path("first"), [go.wait("go"), ["exit"]]]);
    let profile = json!({
        "prompts": [exchange(1, &[]), exchange(2, &[]), [["exit"]]],
        "resumed": [first, ["update", {"sessionUpdate": "replay_complete"}]],
    });
    let mut agent = after(2, profile).await;
    act(&mut agent, turn("t3")).await;
    eventually(|| shown(&agent) == ["t1", "t2", "t3"]).await;
    assert_eq!(act(&mut agent, cut(Some("t1"))).await, None);
    assert_eq!(act(&mut agent, turn("t4")).await, None);
    assert_eq!(shown(&agent), ["t1", "t4…"]);
    go.give("go");
    eventually(|| shown(&agent) == ["t1", "t2", "t3", "t4"]).await;
    let unsent = turn_text(&agent, "t4");
    assert!(unsent.contains("did not go back"), "{unsent}");
    assert_eq!(agent.sent("session/prompt").len(), 3);
    assert_eq!(agent.sent("session/resume").len(), 2);
    assert_eq!(agent.sent("session/rewind"), Vec::<Value>::new());
}

#[tokio::test]
async fn an_agent_that_takes_too_long_to_go_back_gets_its_turns_back() {
    let go = Signals::new();
    let profile = json!({
        "prompts": exchanges(3),
        "on": {"session/rewind": {"steps": [go.wait("go"), rewound("c2")]}},
    });
    let limit = Duration::from_millis(200);
    let agent = CustomAgent::start_v2(MOCK_V2_AGENT, profile, json!({}), limit).await;
    let mut agent = answered(agent, 2).await;
    assert_eq!(act(&mut agent, cut(Some("t1"))).await, None);
    eventually(|| shown(&agent) == ["t1", "t2"]).await;
    // It did go back after all, so the chat follows.
    go.give("go");
    eventually(|| shown(&agent) == ["t1"]).await;
    assert_eq!(offered(&agent), [("c1".to_owned(), json!({}))]);
    assert_eq!(act(&mut agent, turn("t3")).await, None);
    eventually(|| shown(&agent) == ["t1", "t3"]).await;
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
    // One stopped before that never goes out.
    eventually(|| agent.sent("session/prompt").len() == 2).await;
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

/// claude-agent-acp takes the method in ACP v1 too, from a client that says so.
#[tokio::test]
async fn an_agent_goes_back_in_acp_v1_too() {
    // It does not tell a prompt again, so a point is after what came before it.
    let point = json!({"sessionUpdate": "cursor_update", "cursorId": "c2",
        "capabilities": {"rewind": {}},
        "anchor": {"type": "agent_message", "messageId": "m1", "position": "after"}});
    let profile = json!({
        "initialize": {"protocolVersion": 1, "agentCapabilities": {"loadSession": true}},
        "on": {
            "session/new": {"result": {"sessionId": "s-1"}},
            "session/prompt": {
                "updates": [says("m1")[1].clone(), point],
                "result": {"stopReason": "end_turn"},
            },
            "session/rewind": {"updates": [rewound("c2")[1].clone()], "result": {}},
        },
    });
    let agent = CustomAgent::start_as(super::conformance_tests::MOCK_AGENT, profile, false).await;
    let able = &agent.sent("initialize")[0]["clientCapabilities"]["session"];
    assert_eq!(able["rewind"], json!({}));
    let mut agent = answered(agent, 2).await;
    assert_eq!(
        offered(&agent),
        [("c2".to_owned(), json!({"turnId": "t1"}))]
    );
    assert_eq!(act(&mut agent, cut(Some("t1"))).await, None);
    eventually(|| offered(&agent).is_empty()).await;
    assert_eq!(shown(&agent), ["t1"]);
    assert_eq!(agent.sent("session/rewind").len(), 1);
    assert_eq!(agent.sent("session/new").len(), 1);
}

/// The same steps of an agent that can only fork at its cursors.
fn only_forks(steps: &Value) -> Value {
    let steps = steps.to_string();
    serde_json::from_str(&steps.replace(r#""rewind":{}"#, r#""fork":{}"#)).unwrap()
}

/// The history up to the first exchange, told again, with its end.
fn first_told_again() -> Value {
    let end = json!(["update", {"sessionUpdate": "cursor_update", "cursorId": "end",
        "capabilities": {"fork": {}},
        "anchor": {"type": "agent_message", "messageId": "m1", "position": "after"}}]);
    let over = json!(["update", {"sessionUpdate": "replay_complete"}]);
    only_forks(&json!([
        user("u1"),
        cursor("c1", "u1"),
        says("m1"),
        end,
        over
    ]))
}

#[tokio::test]
async fn an_agent_that_can_only_fork_goes_on_in_a_copy() {
    let profile = json!({
        "capabilities": {"session": {"fork": {}}},
        "prompts": {
            "s-1": only_forks(&exchanges(3)),
            "s-2": only_forks(&json!([exchange(4, &[])])),
        },
        "resumed": {"s-2": first_told_again()},
        "on": {"session/fork": {"result": {"sessionId": "s-2"}}},
    });
    let mut agent = after(3, profile).await;
    let kept = agent.dispatcher.chat_state(&agent.chat).unwrap().turns[0].clone();
    for (from, cursor, prompts) in [("s-1", "c2", 4), ("s-2", "end", 5)] {
        let forks = agent.sent("session/fork").len();
        assert_eq!(act(&mut agent, cut(Some("t1"))).await, None);
        let next = format!("again{prompts}");
        assert_eq!(act(&mut agent, turn(&next)).await, None);
        eventually(|| shown(&agent) == ["t1", &next]).await;
        assert!(turn_text(&agent, &next).contains("m4"));
        let turns = agent.dispatcher.chat_state(&agent.chat).unwrap().turns;
        assert_eq!(turns[0], kept);
        let fork = agent.sent("session/fork")[forks].clone();
        assert_eq!(
            (&fork["sessionId"], &fork["cursorId"]),
            (&json!(from), &json!(cursor))
        );
        let sent = agent.sent("session/prompt");
        assert_eq!(sent.len(), prompts);
        assert_eq!(sent[prompts - 1]["sessionId"], "s-2");
        assert_eq!(
            offered(&agent),
            [
                ("c1".to_owned(), json!({})),
                ("end".to_owned(), json!({"turnId": "t1"})),
                ("c4".to_owned(), json!({"turnId": "t1"})),
            ]
        );
    }
    assert_eq!(agent.sent("session/rewind"), Vec::<Value>::new());
}

/// An agent that does not tell prompts again places a cursor behind the last
/// thing it said, also below a message that was stopped before it said more.
#[tokio::test]
async fn a_message_stopped_at_once_goes_only_when_it_is_cut() {
    let before = |id: &str| {
        json!(["update", {"sessionUpdate": "cursor_update", "cursorId": id,
            "capabilities": {"rewind": {}},
            "anchor": {"type": "agent_message", "messageId": "m1", "position": "after"}}])
    };
    let prompt = |updates: &[Value], reason: &str| {
        let updates: Vec<&Value> = updates.iter().map(|step| &step[1]).collect();
        json!({"updates": updates, "result": {"stopReason": reason}})
    };
    for (kept, point) in [("t1", "c2"), ("t2", "c3")] {
        let profile = json!({
            "initialize": {"protocolVersion": 1, "agentCapabilities": {"loadSession": true}},
            "on": {
                "session/prompt": [
                    prompt(&[says("m1")], "end_turn"),
                    prompt(&[before("c2")], "cancelled"),
                    prompt(&[before("c3"), says("m3")], "end_turn"),
                ],
                "session/rewind": {"updates": [rewound(point)[1].clone()], "result": {}},
            },
        });
        let script = super::conformance_tests::MOCK_AGENT;
        let agent = CustomAgent::start_as(script, profile, false).await;
        let mut agent = answered(agent, 3).await;
        assert_eq!(act(&mut agent, cut(Some(kept))).await, None);
        eventually(|| !agent.sent("session/rewind").is_empty()).await;
        assert_eq!(agent.sent("session/rewind")[0]["cursorId"], point);
        eventually(|| shown(&agent).last().unwrap() == kept).await;
    }
}

/// A chat longer than the list of cursors that clients get.
#[tokio::test]
async fn a_long_chat_can_be_cut_near_its_start() {
    let profile = json!({
        "prompts": exchanges(70),
        "on": {"session/rewind": {"steps": [rewound("c2")]}},
    });
    let mut agent = after(70, profile).await;
    assert_eq!(offered(&agent).len(), 64);
    assert_eq!(offered(&agent)[0].0, "c7");
    assert_eq!(act(&mut agent, cut(Some("t1"))).await, None);
    eventually(|| offered(&agent) == [("c1".to_owned(), json!({}))]).await;
    assert_eq!(shown(&agent), ["t1"]);
    assert_eq!(agent.sent("session/rewind")[0]["cursorId"], "c2");
}

/// The agent's session is as it was, so the chat goes on with all of it.
#[tokio::test]
async fn a_copy_that_does_not_start_leaves_the_whole_history() {
    let refused = json!({"error": {"code": -32602, "message": "compacted since"}});
    for (fork, why) in [
        (refused, "compacted since"),
        (json!({"steps": [["exit"]]}), "did not go back"),
    ] {
        let profile = json!({
            "capabilities": {"session": {"fork": {}}},
            "prompts": only_forks(&exchanges(2)),
            "on": {"session/fork": fork},
        });
        let mut agent = after(2, profile).await;
        let before = agent.dispatcher.chat_state(&agent.chat).unwrap().turns;
        assert_eq!(act(&mut agent, cut(Some("t1"))).await, None);
        assert_eq!(act(&mut agent, turn("t3")).await, None);
        eventually(|| shown(&agent) == ["t1", "t2", "t3"]).await;
        let turns = agent.dispatcher.chat_state(&agent.chat).unwrap().turns;
        assert_eq!(turns[..2], before);
        assert!(turn_text(&agent, "t3").contains(why));
        assert_eq!(agent.sent("session/prompt").len(), 2);
        assert_eq!(act(&mut agent, turn("t4")).await, None);
        eventually(|| agent.sent("session/prompt").len() == 3).await;
        assert_eq!(agent.sent("session/resume")[0]["sessionId"], "s-1");
        assert_eq!(agent.sent("session/prompt")[2]["sessionId"], "s-1");
    }
}

/// One set after the cut is newer than one that the old session never answered.
#[tokio::test]
async fn the_last_setting_goes_to_the_new_session() {
    let model = json!({"configId": "model", "name": "Model", "type": "select",
        "currentValue": "a", "options": [{"value": "a", "name": "A"},
            {"value": "b", "name": "B"}, {"value": "c", "name": "C"}]});
    let mut first = exchange(1, &[]);
    first.as_array_mut().unwrap().remove(3);
    let profile = json!({
        "setup": {"configOptions": [model]},
        "prompts": [first],
        "on": {"session/set_config_option": {"steps": [["wait_for", "session/close"]]}},
    });
    let mut agent = after(1, profile).await;
    // Keeps the process, and with it the request, when the first one closes.
    let other = json!({"channel": "ahp-session:/other", "provider": "helper",
        "workingDirectories": ["file:///tmp"]});
    let answer = agent.call("createSession", other).await;
    assert!(answer.get("error").is_none(), "{answer}");
    eventually(|| agent.sent("session/new").len() == 2).await;
    assert_eq!(agent.set(json!({"model": "b"})).await, None);
    eventually(|| agent.sent("session/set_config_option").len() == 1).await;
    assert_eq!(act(&mut agent, cut(None)).await, None);
    eventually(|| shown(&agent).is_empty()).await;
    assert_eq!(agent.set(json!({"model": "c"})).await, None);
    assert_eq!(act(&mut agent, turn("t2")).await, None);
    eventually(|| agent.sent("session/set_config_option").len() >= 2).await;
    let sent = agent.sent("session/set_config_option");
    assert_eq!(sent[1]["value"], "c", "{sent:?}");
}

/// The first message after a cut of the whole chat can fail and be edited too.
#[tokio::test]
async fn a_message_whose_new_session_failed_can_be_cut() {
    let files = Signals::new();
    let plain = |n: usize| {
        let mut steps = exchange(n, &[]);
        steps.as_array_mut().unwrap().remove(3);
        steps
    };
    let profile = json!({"prompts": [plain(1)]});
    let failing = files.path("fail");
    let script = MOCK_V2_AGENT.replace(
        "    elif method == \"session/new\":\n",
        &format!(
            "    elif method == \"session/new\" and os.path.exists({failing:?}):\n        \
             send({{\"id\": request_id, \"error\": {{\"code\": -32603, \"message\": \"busy\"}}}})\n    \
             elif method == \"session/new\":\n"
        ),
    );
    let agent = CustomAgent::start_as(&script, profile, true).await;
    let mut agent = answered(agent, 1).await;
    files.give("fail");
    for id in ["t2", "t3"] {
        assert_eq!(act(&mut agent, cut(None)).await, None);
        assert_eq!(act(&mut agent, turn(id)).await, None);
        eventually(|| shown(&agent) == [id]).await;
        assert!(turn_text(&agent, id).contains("busy"));
        let over = agent.dispatcher.clone();
        eventually(|| !over.is_rewinding(CustomAgent::SESSION)).await;
    }
}

/// No agent has a cursor before its first message, which all of them can start
/// from anew.
#[tokio::test]
async fn a_chat_cut_before_its_first_message_starts_anew() {
    let acp = json!({"systemPrompt": {"mode": "append",
        "content": [{"type": "text", "text": "Be brief."}]}});
    let plain = |n: usize| {
        let mut steps = exchange(n, &[]);
        steps.as_array_mut().unwrap().remove(3);
        steps
    };
    let profile = json!({"prompts": [plain(1), plain(2)]});
    let limit = Duration::from_mins(1);
    let agent = CustomAgent::start_v2(MOCK_V2_AGENT, profile, acp, limit).await;
    let mut agent = answered(agent, 2).await;
    assert_eq!(act(&mut agent, cut(None)).await, None);
    assert_eq!(act(&mut agent, turn("t3")).await, None);
    eventually(|| shown(&agent) == ["t3"]).await;
    assert_eq!(agent.sent("session/new").len(), 2);
    assert_eq!(agent.sent("session/resume"), Vec::<Value>::new());
    assert_eq!(first_text(&agent, 2), "Be brief.");
    assert!(turn_text(&agent, "t3").contains("m1"));
}

#[tokio::test]
async fn a_cut_that_takes_nothing_makes_no_copy() {
    let end = json!(["update", {"sessionUpdate": "cursor_update", "cursorId": "end",
        "capabilities": {"fork": {}},
        "anchor": {"type": "agent_message", "messageId": "m1", "position": "after"}}]);
    let profile = json!({
        "capabilities": {"session": {"fork": {}}},
        "prompts": [exchange(1, &[end]), exchange(2, &[])],
    });
    let mut agent = after(1, profile).await;
    assert_eq!(act(&mut agent, cut(Some("t1"))).await, None);
    assert_eq!(act(&mut agent, turn("t2")).await, None);
    eventually(|| shown(&agent) == ["t1", "t2"]).await;
    assert_eq!(agent.sent("session/fork"), Vec::<Value>::new());
    assert_eq!(agent.sent("session/prompt")[1]["sessionId"], "s-1");
}

/// The agent can put a stopped message in only once the next one is on its way.
#[tokio::test]
async fn a_late_message_belongs_to_the_turn_it_was_sent_for() {
    let mut third = vec![user("u2"), cursor("c2", "u2")];
    third.extend(exchange(3, &[]).as_array().unwrap().clone());
    let profile = json!({"prompts": [
        exchange(1, &[]),
        [["wait_for", "session/cancel"], ["answer", "u2"]],
        third,
    ]});
    let mut agent = after(1, profile).await;
    act(&mut agent, turn("t2")).await;
    // One stopped before that never goes out.
    eventually(|| agent.sent("session/prompt").len() == 2).await;
    let stop = json!({"type": "chat/turnCancelled", "turnId": "t2", "duration": 1});
    act(&mut agent, stop).await;
    act(&mut agent, turn("t3")).await;
    eventually(|| shown(&agent) == ["t1", "t2", "t3"]).await;
    assert_eq!(
        offered(&agent),
        [
            ("c1".to_owned(), json!({})),
            ("c2".to_owned(), json!({"turnId": "t1"})),
            ("c3".to_owned(), json!({"turnId": "t2"})),
        ]
    );
}

fn first_text(agent: &CustomAgent, prompt: usize) -> Value {
    agent.sent("session/prompt")[prompt]["prompt"][0]["text"].clone()
}

#[tokio::test]
async fn instructions_go_out_again_when_the_prompt_that_had_them_is_gone() {
    let acp = json!({"systemPrompt": {"mode": "append",
        "content": [{"type": "text", "text": "Be brief."}]}});
    let profile = json!({
        "capabilities": {"session": {"fork": {}}},
        "prompts": [
            exchange(1, &[]), exchange(2, &[]), exchange(3, &[]), exchange(4, &[]),
            exchange(5, &[]), exchange(6, &[]),
        ],
        "on": {
            "session/rewind": {"steps": [rewound("c1")]},
            "session/fork": {"result": {"sessionId": "s-2"}},
        },
    });
    let limit = Duration::from_mins(1);
    let agent = CustomAgent::start_v2(MOCK_V2_AGENT, profile, acp, limit).await;
    let mut agent = answered(agent, 2).await;
    assert_eq!(first_text(&agent, 0), "Be brief.");
    assert_eq!(first_text(&agent, 1), "t2");
    assert_eq!(act(&mut agent, cut(None)).await, None);
    act(&mut agent, turn("t3")).await;
    eventually(|| shown(&agent) == ["t3"]).await;
    assert_eq!(first_text(&agent, 2), "Be brief.");
    act(&mut agent, turn("t4")).await;
    eventually(|| shown(&agent) == ["t3", "t4"]).await;
    assert_eq!(first_text(&agent, 3), "t4");
}

/// A turn that the agent drops ends no other way, and what waited for its end
/// must still go out.
#[tokio::test]
async fn a_queued_message_follows_a_turn_the_agent_dropped() {
    let go = Signals::new();
    let undo = [go.wait("go"), state("idle"), rewound("c2")];
    let mut second = exchange(2, &[]);
    let steps = second.as_array_mut().unwrap();
    steps.pop();
    // The work goes on while the agent goes back.
    steps.extend([undo[0].clone(), undo[2].clone(), undo[1].clone()]);
    let profile = json!({"prompts": [exchange(1, &[]), second, exchange(3, &[])]});
    let mut agent = after(1, profile).await;
    act(&mut agent, turn("t2")).await;
    eventually(|| offered(&agent).len() == 2).await;
    let queued = json!({"type": "chat/pendingMessageSet", "kind": "queued", "id": "q1",
        "message": {"text": "next", "origin": {"kind": "user"}}});
    assert_eq!(act(&mut agent, queued).await, None);
    go.give("go");
    eventually(|| agent.sent("session/prompt").len() == 3).await;
    eventually(|| shown(&agent).len() == 2 && !shown(&agent)[1].ends_with('…')).await;
    assert_eq!(shown(&agent)[0], "t1");
    assert_ne!(shown(&agent)[1], "t2");
}

/// What the agent did by itself between the cut and its answer is of the
/// history that went.
#[tokio::test]
async fn work_of_the_agent_until_it_went_back_goes_too() {
    for waiting in [false, true] {
        let go = Signals::new();
        let steps = [
            go.wait("start"),
            state("running"),
            says("background"),
            go.wait("go"),
            state("idle"),
            rewound("c2"),
        ];
        let profile = json!({
            "prompts": exchanges(3),
            "on": {"session/rewind": {"steps": steps}},
        });
        let mut agent = after(2, profile).await;
        assert_eq!(act(&mut agent, cut(Some("t1"))).await, None);
        if waiting {
            assert_eq!(act(&mut agent, turn("t3")).await, None);
        }
        go.give("start");
        let chat = || {
            let state = agent.dispatcher.chat_state(&agent.chat).unwrap();
            serde_json::to_value(state).unwrap().to_string()
        };
        eventually(|| chat().contains("background")).await;
        go.give("go");
        let left: &[&str] = if waiting { &["t1", "t3"] } else { &["t1"] };
        eventually(|| shown(&agent) == left).await;
        assert!(!chat().contains("background"), "{}", chat());
    }
}

/// The same for an agent that goes on in a copy, which does not have what the
/// agent says while it stops.
#[tokio::test]
async fn work_of_the_agent_until_its_copy_took_over_goes_too() {
    let refused = json!({"error": {"code": -32602, "message": "compacted since"}});
    let forked = json!({"result": {"sessionId": "s-2"}});
    for (fork, waiting) in [(&forked, false), (&forked, true), (&refused, false)] {
        let go = Signals::new();
        let profile = json!({
            "capabilities": {"session": {"fork": {}}},
            "prompts": {"s-1": only_forks(&exchanges(2)), "s-2": only_forks(&exchanges(3))},
            "on": {
                "session/close": {"steps": [go.wait("go"), state("running"), says("background")]},
                "session/fork": fork,
            },
        });
        let mut agent = after(2, profile).await;
        assert_eq!(act(&mut agent, cut(Some("t1"))).await, None);
        if waiting {
            assert_eq!(act(&mut agent, turn("t3")).await, None);
        }
        go.give("go");
        let chat = || {
            let state = agent.dispatcher.chat_state(&agent.chat).unwrap();
            serde_json::to_value(state).unwrap().to_string()
        };
        if *fork == refused {
            // The agent still has it, and nothing is left running.
            eventually(|| shown(&agent).len() == 3).await;
            assert_eq!(shown(&agent)[..2], ["t1", "t2"]);
            assert!(chat().contains("background"));
        } else {
            let left: &[&str] = if waiting { &["t1", "t3"] } else { &["t1"] };
            eventually(|| shown(&agent) == left && !chat().contains("background")).await;
        }
        assert_eq!(act(&mut agent, turn("t4")).await, None);
        eventually(|| shown(&agent).last().unwrap() == "t4").await;
    }
}

/// A copy can count its cursors anew. Those from before it are then other
/// points, or none.
#[tokio::test]
async fn a_copy_has_only_the_cursors_it_announced() {
    let end = |id: &str, message: &str| {
        json!(["update", {"sessionUpdate": "cursor_update", "cursorId": id,
            "capabilities": {"fork": {}},
            "anchor": {"type": "agent_message", "messageId": message, "position": "after"}}])
    };
    let said = |n: usize, id: &str| {
        let mut steps = exchange(n, &[end(id, &format!("m{n}"))]);
        steps.as_array_mut().unwrap().remove(3);
        steps
    };
    let over = json!(["update", {"sessionUpdate": "replay_complete"}]);
    let told = json!([
        user("u1"),
        says("m1"),
        user("u2"),
        says("m2"),
        end("c1", "m2"),
        over
    ]);
    for replay in [json!([]), told] {
        let tells = replay != json!([]);
        let profile = json!({
            "capabilities": {"session": {"fork": {}}},
            "prompts": {
                "s-1": [said(1, "c1"), said(2, "c2"), said(3, "c3")],
                "s-2": [said(4, "c2")],
            },
            "resumed": {"s-2": replay},
            "on": {"session/fork": {"result": {"sessionId": "s-2"}}},
        });
        let mut agent = after(3, profile).await;
        assert_eq!(act(&mut agent, cut(Some("t2"))).await, None);
        assert_eq!(act(&mut agent, turn("t4")).await, None);
        eventually(|| shown(&agent) == ["t1", "t2", "t4"]).await;
        let mut points = vec![("c2".to_owned(), json!({"turnId": "t4"}))];
        if tells {
            points.insert(0, ("c1".to_owned(), json!({"turnId": "t2"})));
        }
        eventually(|| offered(&agent) == points).await;
        assert!(act(&mut agent, cut(Some("t1"))).await.is_some());
    }
}

/// The session it was copied from goes on, and has other points by those ids.
#[tokio::test]
async fn a_copy_that_did_not_last_leaves_no_cursor() {
    let end = |id: &str, message: &str| {
        json!(["update", {"sessionUpdate": "cursor_update", "cursorId": id,
            "capabilities": {"fork": {}},
            "anchor": {"type": "agent_message", "messageId": message, "position": "after"}}])
    };
    let said = |n: usize| {
        let mut steps = exchange(n, &[end(&format!("c{n}"), &format!("m{n}"))]);
        steps.as_array_mut().unwrap().remove(3);
        steps
    };
    let over = json!(["update", {"sessionUpdate": "replay_complete"}]);
    let told = json!([
        user("u1"),
        says("m1"),
        user("u2"),
        says("m2"),
        end("c1", "m2"),
        over,
        ["exit"]
    ]);
    let profile = json!({
        "capabilities": {"session": {"fork": {}}},
        "prompts": [said(1), said(2), said(3)],
        "resumed": {"s-2": told},
        "on": {"session/fork": {"result": {"sessionId": "s-2"}}},
    });
    let mut agent = after(3, profile).await;
    let known = offered(&agent);
    assert_eq!(act(&mut agent, cut(Some("t2"))).await, None);
    eventually(|| agent.sent("session/resume").len() == 1).await;
    eventually(|| shown(&agent) == ["t1", "t2", "t3"]).await;
    eventually(|| offered(&agent) == known).await;
}

/// Nor does the host go by the old ones when the agent cannot tell what is in
/// the copy.
#[tokio::test]
async fn a_copy_that_tells_no_history_keeps_no_cursor() {
    let says_end = |n: usize| {
        let end = json!({"sessionUpdate": "cursor_update", "cursorId": format!("c{n}"),
            "capabilities": {"fork": {}},
            "anchor": {"type": "agent_message", "messageId": format!("m{n}"), "position": "after"}});
        json!({"updates": [says(&format!("m{n}"))[1], end], "result": {"stopReason": "end_turn"}})
    };
    let profile = json!({
        "initialize": {"protocolVersion": 1, "agentCapabilities": {
            "sessionCapabilities": {"fork": {}, "close": {}}}},
        "on": {
            "session/prompt": [says_end(1), says_end(2), says_end(3)],
            "session/fork": {"result": {"sessionId": "s-2"}},
        },
    });
    let script = super::conformance_tests::MOCK_AGENT;
    let agent = CustomAgent::start_as(script, profile, false).await;
    let mut agent = answered(agent, 3).await;
    assert_eq!(offered(&agent).len(), 3);
    assert_eq!(act(&mut agent, cut(Some("t2"))).await, None);
    eventually(|| offered(&agent).is_empty()).await;
    assert_eq!(shown(&agent), ["t1", "t2"]);
    assert_eq!(agent.sent("session/fork")[0]["cursorId"], "c2");
    assert!(act(&mut agent, cut(Some("t1"))).await.is_some());
}

#[tokio::test]
async fn a_cursor_after_all_of_a_turn_can_be_cut_at_once_it_is_over() {
    let end = json!(["update", {"sessionUpdate": "cursor_update", "cursorId": "end",
        "capabilities": {"rewind": {}},
        "anchor": {"type": "agent_message", "messageId": "m1", "position": "after"}}]);
    let more = json!(["update", {"sessionUpdate": "cursor_update", "cursorId": "more",
        "capabilities": {"rewind": {}},
        "anchor": {"type": "user_message", "messageId": "u1", "position": "after"}}]);
    let profile = json!({
        "prompts": [exchange(1, &[end, more]), exchange(2, &[])],
        "on": {"session/rewind": {"steps": [rewound("end")]}},
    });
    let agent = after(2, profile).await;
    assert_eq!(
        offered(&agent)[..3],
        [
            ("c1".to_owned(), json!({})),
            ("end".to_owned(), json!({"turnId": "t1"})),
            ("more".to_owned(), Value::Null),
        ]
    );
}

/// The agent goes back before it hears of a new message: the note shows there.
#[tokio::test]
async fn the_note_that_the_agent_went_back_shows_in_an_open_turn() {
    let inside = json!(["update", {"sessionUpdate": "cursor_update", "cursorId": "in",
        "capabilities": {"fork": {}},
        "anchor": {"type": "agent_message", "messageId": "m1", "position": "before"}}]);
    for (point, noted) in [("in", true), ("unknown", true), ("c1", false)] {
        let mut second = vec![rewound(point)];
        second.extend(exchange(2, &[]).as_array().unwrap().clone());
        let profile = json!({"prompts": [exchange(1, &[inside.clone()]), second]});
        let mut agent = after(1, profile).await;
        act(&mut agent, turn("t2")).await;
        let left: &[&str] = if noted { &["t1", "t2"] } else { &["t2"] };
        eventually(|| shown(&agent) == left).await;
        let said = turn_text(&agent, "t2");
        assert_eq!(said.contains("went back"), noted, "{point}: {said}");
        assert!(said.contains("m2"), "{said}");
    }
}

/// A restarted agent can have other ids for the same positions.
#[tokio::test]
async fn a_cut_uses_the_cursor_the_restarted_agent_has_there() {
    let profile = json!({
        "prompts": [exchange(1, &[]), exchange(2, &[]), [["exit"]]],
        "resumed": [
            user("u1"), cursor("d1", "u1"), says("m1"),
            user("u2"), cursor("d2", "u2"), says("m2"),
            ["update", {"sessionUpdate": "replay_complete"}],
        ],
        "on": {"session/rewind": {"steps": [rewound("d2")]}},
    });
    let mut agent = after(2, profile).await;
    act(&mut agent, turn("t3")).await;
    eventually(|| shown(&agent) == ["t1", "t2", "t3"]).await;
    assert_eq!(act(&mut agent, cut(Some("t1"))).await, None);
    eventually(|| offered(&agent) == [("d1".to_owned(), json!({}))]).await;
    assert_eq!(
        agent.sent("session/rewind"),
        [json!({"sessionId": "s-1", "cursorId": "d2"})]
    );
    assert_eq!(shown(&agent), ["t1"]);
}

/// Positions the chat cannot place, and later ones in a turn that stays, are
/// gone with what came after the point.
#[tokio::test]
async fn cursors_at_what_is_gone_are_no_longer_offered() {
    let at = |id: &str, kind: &str, key: &str, of: &str| {
        json!(["update", {"sessionUpdate": "cursor_update", "cursorId": id,
            "capabilities": {"fork": {}},
            "anchor": {"type": kind, key: of, "position": "before"}}])
    };
    let more = [
        at("early", "compaction", "compactionId", "k0"),
        at("in", "agent_message", "messageId", "m1"),
        says("m1b"),
        at("tail", "agent_message", "messageId", "m1b"),
        at("late", "compaction", "compactionId", "k1"),
    ];
    let undo = [state("idle"), rewound("in")];
    let profile = json!({"prompts": [exchange(1, &more), exchange(2, &undo)]});
    let mut agent = after(1, profile).await;
    assert_eq!(offered(&agent).len(), 5);
    act(&mut agent, turn("t2")).await;
    eventually(|| offered(&agent).len() == 2).await;
    let left: Vec<String> = offered(&agent).into_iter().map(|(id, _)| id).collect();
    assert_eq!(left, ["c1", "early"]);
}

fn stop(id: &str) -> Value {
    json!({"type": "chat/turnCancelled", "turnId": id, "duration": 1})
}

fn queued(id: &str) -> Value {
    json!({"type": "chat/pendingMessageSet", "kind": "queued", "id": id,
        "message": {"text": "next", "origin": {"kind": "user"}}})
}

/// What the stopped prompt still says must not open a turn nobody can end.
#[tokio::test]
async fn a_refused_cut_after_a_stop_leaves_the_chat_free() {
    let go = Signals::new();
    let second = json!([
        ["answer", "u2"],
        state("running"),
        user("u2"),
        cursor("c2", "u2"),
        says("m2"),
        ["wait_for", "session/rewind"],
        go.wait("more"),
        says("late"),
        ["update", {"sessionUpdate": "session_info_update", "title": "Said"}],
        go.wait("end"),
        ["update", {"sessionUpdate": "state_update", "state": "idle", "stopReason": "cancelled"}],
    ]);
    let profile = json!({
        "prompts": [exchange(1, &[]), second, exchange(3, &[])],
        "on": {"session/rewind": {"steps": [go.wait("go")], "error": {"code": -32602, "message": "busy"}}},
    });
    let mut agent = after(1, profile).await;
    act(&mut agent, turn("t2")).await;
    eventually(|| turn_text(&agent, "t2").contains("m2")).await;
    act(&mut agent, stop("t2")).await;
    assert_eq!(act(&mut agent, cut(Some("t1"))).await, None);
    assert_eq!(act(&mut agent, turn("t3")).await, None);
    go.give("go");
    eventually(|| shown(&agent) == ["t1", "t2", "t3"]).await;
    go.give("more");
    let title = || {
        agent
            .dispatcher
            .session_state(CustomAgent::SESSION)
            .unwrap()
            .title
    };
    eventually(|| title() == "Said").await;
    assert_eq!(shown(&agent), ["t1", "t2", "t3"]);
    go.give("end");
    assert_eq!(act(&mut agent, turn("t4")).await, None);
    eventually(|| shown(&agent) == ["t1", "t2", "t3", "t4"]).await;
    let said = turn_text(&agent, "t4");
    assert!(said.contains("m3") && !said.contains("late"), "{said}");
}

/// The agent says that the turn is over first, as the protocol has it.
#[tokio::test]
async fn a_queued_message_follows_a_turn_cancelled_by_going_back() {
    let go = Signals::new();
    let over = json!(["update", {"sessionUpdate": "state_update", "state": "idle",
        "stopReason": "cancelled"}]);
    let mut second = exchange(2, &[]);
    let steps = second.as_array_mut().unwrap();
    steps.pop();
    steps.extend([go.wait("go"), over, rewound("c2")]);
    let profile = json!({"prompts": [exchange(1, &[]), second, exchange(3, &[])]});
    let mut agent = after(1, profile).await;
    act(&mut agent, turn("t2")).await;
    eventually(|| offered(&agent).len() == 2).await;
    assert_eq!(act(&mut agent, queued("q1")).await, None);
    go.give("go");
    eventually(|| agent.sent("session/prompt").len() == 3).await;
    eventually(|| shown(&agent).len() == 2 && !shown(&agent)[1].ends_with('…')).await;
    assert_ne!(shown(&agent)[1], "t2");
}

#[tokio::test]
async fn a_queued_message_waits_when_the_client_stopped_the_turn() {
    let mut second = exchange(2, &[]);
    let steps = second.as_array_mut().unwrap();
    steps.pop();
    steps.extend([
        json!(["wait_for", "session/cancel"]),
        json!(["update", {"sessionUpdate": "state_update", "state": "idle",
            "stopReason": "cancelled"}]),
        rewound("c2"),
    ]);
    let profile = json!({"prompts": [exchange(1, &[]), second, exchange(3, &[])]});
    let mut agent = after(1, profile).await;
    act(&mut agent, turn("t2")).await;
    eventually(|| offered(&agent).len() == 2).await;
    assert_eq!(act(&mut agent, queued("q1")).await, None);
    act(&mut agent, stop("t2")).await;
    eventually(|| shown(&agent) == ["t1"]).await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(agent.sent("session/prompt").len(), 2);
}

/// The second exchange, which ends when a client stops it.
fn stoppable() -> Value {
    json!([
        ["answer", "u2"],
        state("running"),
        user("u2"),
        cursor("c2", "u2"),
        says("m2"),
        ["wait_for", "session/cancel"],
        ["update", {"sessionUpdate": "state_update", "state": "idle", "stopReason": "cancelled"}],
    ])
}

/// The client went on after it stopped a turn, so the queue does too.
#[tokio::test]
async fn an_older_stop_does_not_hold_what_is_queued_behind_a_later_turn() {
    let go = Signals::new();
    let mut third = exchange(3, &[]);
    let steps = third.as_array_mut().unwrap();
    steps.pop();
    steps.extend([go.wait("go"), rewound("c2"), state("idle")]);
    let profile = json!({"prompts": [exchange(1, &[]), stoppable(), third, exchange(4, &[])]});
    let mut agent = after(1, profile).await;
    act(&mut agent, turn("t2")).await;
    eventually(|| turn_text(&agent, "t2").contains("m2")).await;
    act(&mut agent, stop("t2")).await;
    assert_eq!(act(&mut agent, turn("t3")).await, None);
    eventually(|| turn_text(&agent, "t3").contains("m3")).await;
    assert_eq!(act(&mut agent, queued("q1")).await, None);
    go.give("go");
    eventually(|| agent.sent("session/prompt").len() == 4).await;
    eventually(|| shown(&agent).len() == 2 && !shown(&agent)[1].ends_with('…')).await;
    assert_eq!(shown(&agent)[0], "t1");
}

/// The note that the agent went back is a turn of its own in an idle chat, and
/// must not start what the client stopped.
#[tokio::test]
async fn the_note_that_the_agent_went_back_sends_nothing_after_a_stop() {
    let mut second = stoppable();
    second.as_array_mut().unwrap().push(rewound("unknown"));
    let profile =
        json!({"prompts": [exchange(1, &[]), second, exchange(3, &[]), exchange(4, &[])]});
    let mut agent = after(1, profile).await;
    act(&mut agent, turn("t2")).await;
    eventually(|| turn_text(&agent, "t2").contains("m2")).await;
    assert_eq!(act(&mut agent, queued("q1")).await, None);
    act(&mut agent, stop("t2")).await;
    eventually(|| shown(&agent).len() == 3).await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(agent.sent("session/prompt").len(), 2);
    // It goes out once the client goes on.
    assert_eq!(act(&mut agent, turn("t3")).await, None);
    eventually(|| agent.sent("session/prompt").len() == 4).await;
}

/// The turn that the message waits for goes with the history, so nothing else
/// tells of its end.
#[tokio::test]
async fn a_message_queued_behind_the_agents_own_turn_goes_out_after_a_cut() {
    let go = Signals::new();
    let steps = [
        state("running"),
        says("background"),
        go.wait("go"),
        rewound("c2"),
        state("idle"),
    ];
    let profile = json!({
        "prompts": exchanges(3),
        "on": {"session/rewind": {"steps": steps}},
    });
    let mut agent = after(2, profile).await;
    assert_eq!(act(&mut agent, cut(Some("t1"))).await, None);
    eventually(|| shown(&agent).len() == 2).await;
    assert_eq!(act(&mut agent, queued("q1")).await, None);
    go.give("go");
    eventually(|| agent.sent("session/prompt").len() == 3).await;
    eventually(|| shown(&agent).len() == 2 && !shown(&agent)[1].ends_with('…')).await;
    let said = turn_text(&agent, &shown(&agent)[1]);
    assert!(said.contains("m3"), "{said}");
}

/// The host cannot tell whether the agent still has them.
#[tokio::test]
async fn instructions_go_out_again_when_the_agent_went_back_to_nobody_knows_where() {
    let acp = json!({"systemPrompt": {"mode": "append",
        "content": [{"type": "text", "text": "Be brief."}]}});
    let profile = json!({"prompts": [
        exchange(1, &[]), exchange(2, &[rewound("unknown")]), exchange(3, &[]), exchange(4, &[]),
    ]});
    let limit = Duration::from_mins(1);
    let agent = CustomAgent::start_v2(MOCK_V2_AGENT, profile, acp, limit).await;
    let agent = answered(agent, 4).await;
    let first: Vec<Value> = (0..4).map(|prompt| first_text(&agent, prompt)).collect();
    assert_eq!(first, ["Be brief.", "t2", "Be brief.", "t4"]);
}

/// What the agent said on its way back is what counts, not how it answers.
#[tokio::test]
async fn an_error_after_the_agent_went_back_changes_nothing() {
    let unknown = json!(["update", {"sessionUpdate": "cursor_update", "cursorId": "new",
        "capabilities": {"fork": {}},
        "anchor": {"type": "compaction", "compactionId": "k", "position": "after"}}]);
    for failed in [false, true] {
        let mut on = json!({"steps": [rewound("c2"), unknown.clone()]});
        if failed {
            on["error"] = json!({"code": -32603, "message": "odd"});
        }
        let profile = json!({"prompts": exchanges(3), "on": {"session/rewind": on}});
        let mut agent = after(2, profile).await;
        assert_eq!(act(&mut agent, cut(Some("t1"))).await, None);
        assert_eq!(act(&mut agent, turn("t3")).await, None);
        eventually(|| shown(&agent) == ["t1", "t3"]).await;
        assert!(turn_text(&agent, "t3").contains("m3"));
        let left: Vec<String> = offered(&agent).into_iter().map(|(id, _)| id).collect();
        assert_eq!(left, ["c1", "new", "c3"], "{failed}");
    }
}

/// Where a position is counts, not when the agent told of it.
#[tokio::test]
async fn cursors_go_by_their_place_in_a_turn() {
    let at = |id: &str, message: &str, position: &str| {
        json!(["update", {"sessionUpdate": "cursor_update", "cursorId": id,
            "capabilities": {"fork": {}},
            "anchor": {"type": "agent_message", "messageId": message, "position": position}}])
    };
    let more = [
        says("m1b"),
        says("m1c"),
        at("below", "m1c", "before"),
        at("point", "m1b", "before"),
        at("above", "m1", "after"),
    ];
    let undo = [state("idle"), rewound("point")];
    let profile = json!({"prompts": [exchange(1, &more), exchange(2, &undo)]});
    let mut agent = after(1, profile).await;
    assert_eq!(offered(&agent).len(), 4);
    act(&mut agent, turn("t2")).await;
    eventually(|| shown(&agent).len() == 2 && shown(&agent)[1].starts_with("notice")).await;
    eventually(|| offered(&agent).len() == 2).await;
    let left: Vec<String> = offered(&agent).into_iter().map(|(id, _)| id).collect();
    assert_eq!(left, ["c1", "above"]);
}

#[tokio::test]
async fn a_session_on_its_way_back_is_not_forked() {
    let go = Signals::new();
    let profile = json!({
        "capabilities": {"session": {"fork": {}}},
        "prompts": exchanges(2),
        "on": {
            "session/rewind": {"steps": [go.wait("go"), rewound("c2")]},
            "session/fork": {"result": {"sessionId": "s-2"}},
        },
    });
    let mut agent = after(2, profile).await;
    let fork = json!({"channel": "ahp-session:/copy",
        "_meta": {"acp": {"fork": {"session": CustomAgent::SESSION}}}});
    assert_eq!(act(&mut agent, cut(Some("t1"))).await, None);
    let refused = agent.call("createSession", fork.clone()).await;
    let why = refused["error"]["message"].as_str().unwrap_or_default();
    assert!(why.contains("still going back"), "{refused}");
    let delete = json!({"channel": CustomAgent::SESSION, "_meta": {"acp": {"delete": true}}});
    let refused = agent.call("disposeSession", delete).await;
    let why = refused["error"]["message"].as_str().unwrap_or_default();
    assert!(why.contains("still going back"), "{refused}");
    go.give("go");
    eventually(|| offered(&agent).len() == 1).await;
    let answer = agent.call("createSession", fork).await;
    assert!(answer.get("error").is_none(), "{answer}");
}

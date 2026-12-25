//! What a client's action changes for the agent, or why it is refused: the
//! whole host with one scripted agent and one AHP client.

use serde_json::{Value, json};

use super::conformance_tests::{CustomAgent, MOCK_AGENT, eventually};

const SESSION: &str = CustomAgent::SESSION;

/// An agent that opens a session again, with more folders.
fn reopens() -> Value {
    json!({
        "initialize": {"protocolVersion": 1, "agentCapabilities": {
            "loadSession": true, "sessionCapabilities": {"additionalDirectories": {}}}},
        "session": {"configOptions": [{"id": "model", "name": "Model", "type": "select",
            "currentValue": "small", "options": [
                {"value": "small", "name": "Small"}, {"value": "large", "name": "Large"}]}]},
        "prompt_notifications": [{"method": "session/update", "params": {"update": {
            "sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": "All done."}}}}],
    })
}

fn with_servers() -> Value {
    let env = json!([{"name": "TOKEN", "value": "made-up-secret"}]);
    json!({"mcpServers": [
        {"name": "browser", "command": "b", "args": [], "env": env},
        {"name": "notes", "command": "n", "args": [], "env": []}]})
}

async fn start(profile: Value, acp: Value) -> CustomAgent {
    CustomAgent::start_v1(MOCK_AGENT, profile, acp).await
}

fn turn(id: &str, message: Value) -> Value {
    let mut whole = json!({"text": "hi", "origin": {"kind": "user"}});
    whole
        .as_object_mut()
        .unwrap()
        .extend(message.as_object().unwrap().clone());
    json!({"type": "chat/turnStarted", "turnId": id, "startedAt": "2026-12-25T00:00:00Z", "message": whole})
}

fn folder(kind: &str, folder: &str) -> Value {
    json!({"type": format!("session/workingDirectory{kind}"), "directory": folder})
}

fn server(kind: &str, id: &str) -> Value {
    json!({"type": format!("session/mcpServer{kind}Requested"), "id": id})
}

/// Each server the session lists, with its state.
fn servers(agent: &CustomAgent) -> Vec<(String, String)> {
    let state = agent.dispatcher.session_state(SESSION).unwrap();
    let listed = serde_json::to_value(&state.customizations).unwrap();
    assert!(!listed.to_string().contains("made-up-secret"), "{listed}");
    listed
        .as_array()
        .into_iter()
        .flatten()
        .map(|one| {
            (
                one["name"].as_str().unwrap().to_owned(),
                one["state"]["kind"].as_str().unwrap().to_owned(),
            )
        })
        .collect()
}

fn is(name: &str, state: &str) -> (String, String) {
    (name.to_owned(), state.to_owned())
}

/// The names of the servers in the last `session/load`.
fn loaded_servers(agent: &CustomAgent) -> Vec<Value> {
    let loads = agent.sent("session/load");
    let servers = loads.last().unwrap()["mcpServers"].as_array().unwrap();
    servers
        .iter()
        .map(|server| server["name"].clone())
        .collect()
}

async fn ended_turns(agent: &CustomAgent, count: usize) {
    eventually(|| {
        let chat = agent.dispatcher.chat_state(&agent.chat).unwrap();
        chat.active_turn.is_none() && chat.turns.len() == count
    })
    .await;
}

#[tokio::test]
async fn the_agent_gets_each_change_of_the_folders() {
    let mut agent = start(reopens(), json!({})).await;
    let new = &agent.sent("session/new")[0];
    assert_eq!(new["cwd"], "/tmp");
    assert!(new.get("additionalDirectories").is_none(), "{new}");

    let replaced = json!({"type": "session/workingDirectoryReplaced",
        "directory": "file:///var", "replacement": "file:///usr"});
    let steps = [
        (folder("Set", "file:///var"), json!(["/var"])),
        (replaced, json!(["/usr"])),
        (folder("Set", "file:///opt"), json!(["/usr", "/opt"])),
        (folder("Removed", "file:///usr"), json!(["/opt"])),
        (folder("Removed", "file:///opt"), Value::Null),
    ];
    for (index, (action, folders)) in steps.into_iter().enumerate() {
        assert_eq!(agent.dispatch(SESSION, action).await, None);
        eventually(|| agent.sent("session/load").len() == index + 1).await;
        let load = &agent.sent("session/load")[index];
        assert_eq!(load["sessionId"], "s-1");
        assert_eq!(load["cwd"], "/tmp");
        assert_eq!(load["additionalDirectories"], folders);
    }

    // Nothing changes, so the agent goes on undisturbed.
    for action in [
        folder("Set", "file:///tmp"),
        folder("Removed", "file:///nowhere"),
    ] {
        assert_eq!(agent.dispatch(SESSION, action).await, None);
    }
    let chat = agent.chat.clone();
    assert_eq!(agent.dispatch(&chat, turn("t1", json!({}))).await, None);
    ended_turns(&agent, 1).await;
    assert_eq!(agent.sent("session/load").len(), 5);
}

/// A message sent right behind the change waits for the agent, and is answered.
#[tokio::test]
async fn a_message_right_after_a_change_is_answered_by_the_changed_agent() {
    let mut agent = start(reopens(), json!({})).await;
    let chat = agent.chat.clone();
    let change = folder("Set", "file:///var");
    assert_eq!(agent.dispatch(SESSION, change).await, None);
    assert_eq!(agent.dispatch(&chat, turn("t1", json!({}))).await, None);
    ended_turns(&agent, 1).await;
    let state = agent.dispatcher.chat_state(&chat).unwrap();
    let said = serde_json::to_string(&state.turns[0]).unwrap();
    assert!(said.contains("All done."), "{said}");
    assert_eq!(agent.sent("session/load").len(), 1);
    assert_eq!(agent.sent("session/prompt").len(), 1);
}

#[tokio::test]
async fn a_folder_the_agent_cannot_get_is_refused() {
    let mut agent = start(reopens(), json!({})).await;
    let first = json!({"type": "session/workingDirectoryReplaced",
        "directory": "file:///tmp", "replacement": "file:///usr"});
    let unknown = json!({"type": "session/workingDirectoryReplaced",
        "directory": "file:///nowhere", "replacement": "file:///usr"});
    let chat = agent.chat.clone();
    for (channel, action, why) in [
        (SESSION, first, "keeps the folder its session started in"),
        (
            SESSION,
            folder("Removed", "file:///tmp"),
            "keeps the folder",
        ),
        (SESSION, unknown, "no such working directory"),
        (
            SESSION,
            folder("Set", "https://example.com/x"),
            "local file: URI",
        ),
        (
            &chat,
            json!({"type": "chat/workingDirectorySet", "directory": "file:///tmp"}),
            "all of the session's folders",
        ),
    ] {
        let refused = agent.dispatch(channel, action).await.expect(why);
        assert!(refused.contains(why), "{refused}, not {why}");
    }
    let state = agent.dispatcher.session_state(SESSION).unwrap();
    assert_eq!(state.working_directories.unwrap(), ["file:///tmp"]);

    let one =
        json!({"initialize": {"protocolVersion": 1, "agentCapabilities": {"loadSession": true}}});
    let mut agent = start(one, json!({})).await;
    let refused = agent.dispatch(SESSION, folder("Set", "file:///var")).await;
    assert!(refused.unwrap().contains("one folder only"));
    assert_eq!(agent.sent("session/load"), Vec::<Value>::new());
}

#[tokio::test]
async fn an_mcp_server_a_client_stops_and_starts_leaves_and_joins_the_agent() {
    let mut agent = start(reopens(), with_servers()).await;
    assert_eq!(
        servers(&agent),
        [is("browser", "ready"), is("notes", "ready")]
    );
    assert_eq!(
        agent.dispatch(SESSION, server("Stop", "mcp:browser")).await,
        None
    );
    eventually(|| servers(&agent)[0] == is("browser", "stopped")).await;
    eventually(|| !agent.sent("session/load").is_empty()).await;
    assert_eq!(loaded_servers(&agent), ["notes"]);

    // It stays stopped when the agent restarts for something else.
    let change = folder("Set", "file:///var");
    assert_eq!(agent.dispatch(SESSION, change).await, None);
    eventually(|| agent.sent("session/load").len() == 2).await;
    assert_eq!(loaded_servers(&agent), ["notes"]);

    assert_eq!(
        agent
            .dispatch(SESSION, server("Start", "mcp:browser"))
            .await,
        None
    );
    eventually(|| servers(&agent) == [is("browser", "ready"), is("notes", "ready")]).await;
    assert_eq!(loaded_servers(&agent), ["browser", "notes"]);
}

/// The agent runs again without what failed, and the person reads why.
#[tokio::test]
async fn a_server_whose_agent_does_not_start_again_says_so() {
    let mut profile = reopens();
    profile["on"] = json!({"session/load": {"error": {"code": -32000, "message": "no such luck"}}});
    let mut agent = start(profile, with_servers()).await;
    assert_eq!(
        agent
            .dispatch(SESSION, server("Start", "mcp:browser"))
            .await,
        None
    );
    eventually(|| servers(&agent)[0] == is("browser", "error")).await;
    let state = agent.dispatcher.session_state(SESSION).unwrap();
    let shown = serde_json::to_string(&state).unwrap();
    assert!(shown.contains("no such luck"), "{shown}");
}

#[tokio::test]
async fn an_action_nothing_would_act_on_is_refused() {
    let mut agent = start(reopens(), with_servers()).await;
    let tools = json!([{"name": "look", "description": "", "inputSchema": {"type": "object"}}]);
    let offer = |more: Value| {
        let mut client = json!({"clientId": "c1", "tools": []});
        client
            .as_object_mut()
            .unwrap()
            .extend(more.as_object().unwrap().clone());
        json!({"type": "session/activeClientSet", "activeClient": client})
    };
    let plugin = json!([{"type": "plugin", "id": "p", "uri": "file:///p", "name": "P"}]);
    let toggle = |id: &str| {
        json!({"type": "session/customizationToggled", "id": id,
            "enablement": [{"kind": "session", "enabled": false}]})
    };
    let chat = agent.chat.clone();
    let model = |id: &str| json!({"model": {"id": id}});
    let queued = json!({"type": "chat/pendingMessageSet", "kind": "queued", "id": "q1",
        "message": {"text": "hi", "origin": {"kind": "user"}, "model": {"id": "large"}}});
    for (channel, action, why) in [
        (SESSION, server("Stop", "mcp:other"), "lists no MCP server"),
        (SESSION, server("Background", "mcp:browser"), "holds up"),
        (
            SESSION,
            toggle("mcp:browser"),
            "session/mcpServerStopRequested",
        ),
        (SESSION, toggle("other"), "no customization"),
        (SESSION, offer(json!({"tools": tools})), "client's tools"),
        (
            SESSION,
            offer(json!({"customizations": plugin})),
            "client's customizations",
        ),
        (&chat, turn("t1", model("large")), "not set to model"),
        (
            &chat,
            turn("t1", json!({"agent": {"uri": "file:///a.md"}})),
            "custom agent",
        ),
        (&chat, queued, "not set to model"),
    ] {
        let refused = agent.dispatch(channel, action).await.expect(why);
        assert!(refused.contains(why), "{refused}, not {why}");
    }
    assert_eq!(agent.sent("session/prompt"), Vec::<Value>::new());
    assert_eq!(agent.sent("session/load"), Vec::<Value>::new());

    // A client that only says it is there, and the model the agent has.
    assert_eq!(agent.dispatch(SESSION, offer(json!({}))).await, None);
    assert_eq!(
        agent.dispatch(&chat, turn("t1", model("small"))).await,
        None
    );
    ended_turns(&agent, 1).await;
}

/// A restart would cut off what the agent does, so it is refused meanwhile.
#[tokio::test]
async fn a_working_agent_is_not_restarted() {
    let mut profile = reopens();
    profile["prompt_requests"] = json!([{"method": "session/request_permission", "params": {
        "toolCall": {"toolCallId": "c1", "title": "Run it", "kind": "execute", "status": "pending",
            "rawInput": {"command": "ls"}},
        "options": [{"optionId": "yes", "name": "Allow", "kind": "allow_once"},
            {"optionId": "no", "name": "Reject", "kind": "reject_once"}]}}]);
    let mut agent = start(profile, with_servers()).await;
    let chat = agent.chat.clone();
    assert_eq!(agent.dispatch(&chat, turn("t1", json!({}))).await, None);
    let waits = |agent: &CustomAgent| {
        let state = agent.dispatcher.chat_state(&chat).unwrap();
        serde_json::to_string(&state)
            .unwrap()
            .contains("pending-confirmation")
    };
    eventually(|| waits(&agent)).await;
    for action in [
        folder("Set", "file:///var"),
        server("Stop", "mcp:browser"),
        server("Start", "mcp:browser"),
    ] {
        let refused = agent.dispatch(SESSION, action).await.unwrap();
        assert!(refused.contains("which is working"), "{refused}");
    }

    // An answer that carries more than the agent can take is refused whole.
    let answer = |more: Value| {
        let mut answer = json!({"type": "chat/toolCallConfirmed", "turnId": "t1",
            "toolCallId": "c1", "approved": true, "confirmed": "user-action"});
        answer
            .as_object_mut()
            .unwrap()
            .extend(more.as_object().unwrap().clone());
        answer
    };
    let suggestion = json!({"approved": false, "reason": "denied",
        "userSuggestion": {"text": "use rg", "origin": {"kind": "user"}}});
    for (more, why) in [
        (json!({"editedToolInput": "{}"}), "edited tool input"),
        (suggestion, "suggestion"),
        (json!({"selectedOptionId": "no"}), "no such answer"),
        (json!({"selectedOptionId": "other"}), "no such answer"),
    ] {
        let refused = agent.dispatch(&chat, answer(more)).await.expect(why);
        assert!(refused.contains(why), "{refused}");
    }
    assert!(waits(&agent));
    let yes = answer(json!({"selectedOptionId": "yes"}));
    assert_eq!(agent.dispatch(&chat, yes).await, None);
    ended_turns(&agent, 1).await;
    let change = folder("Set", "file:///var");
    assert_eq!(agent.dispatch(SESSION, change).await, None);
    eventually(|| agent.sent("session/load").len() == 1).await;
}

/// AHP has archiving the default chat archive its session.
#[tokio::test]
async fn archiving_the_default_chat_archives_the_session() {
    let mut agent = start(reopens(), json!({})).await;
    let chat = agent.chat.clone();
    for archived in [true, false] {
        let action = json!({"type": "chat/isArchivedChanged", "isArchived": archived});
        assert_eq!(agent.dispatch(&chat, action).await, None);
        let state = agent.dispatcher.session_state(SESSION).unwrap();
        assert_eq!(state.status & 64 != 0, archived);
    }
}

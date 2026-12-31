//! What a client's action changes for the agent, or why it is refused: the
//! whole host with one scripted agent and one AHP client.

use serde_json::{Value, json};

use super::conformance_tests::{CustomAgent, MOCK_AGENT, eventually};

const MOCK_V2_AGENT: &str = include_str!("mock_acp_v2_agent.py");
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
    let same = folder("Set", "file:///tmp");
    assert_eq!(agent.dispatch(SESSION, same).await, None);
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

/// Claude Code and Codex know a session only from its first message on, so one
/// that had none starts over. One that had a message is never replaced.
#[tokio::test]
async fn a_change_before_the_first_message_starts_the_session_over() {
    let script = MOCK_AGENT.replace(
        "    elif method in (\"session/load\", ",
        "    elif method == \"session/load\" and not os.path.exists(os.environ[\"MOCK_ACP_TRANSCRIPT\"] + \".kept\"):
        send({\"jsonrpc\": \"2.0\", \"id\": request_id,
              \"error\": {\"code\": -32002, \"message\": \"Resource not found\"}})
    elif method in (\"session/load\", ",
    );
    assert_ne!(script, MOCK_AGENT);
    // As with a real agent, no two sessions have the same id.
    let script = script.replace("f\"s-{sessions}\"", "f\"s-{os.getpid()}-{sessions}\"");
    let mut profile = reopens();
    profile["initialize"]["agentCapabilities"]["sessionCapabilities"]["title"] = json!({});
    profile["on"] = json!({"session/set_title": {"result": {"title": "Mine"}}});
    let mut agent = CustomAgent::start_v1(&script, profile, with_servers()).await;
    let rename = json!({"type": "session/titleChanged", "title": "Mine"});
    assert_eq!(agent.dispatch(SESSION, rename).await, None);
    eventually(|| agent.sent("session/set_title").len() == 1).await;
    assert_eq!(
        agent.dispatch(SESSION, server("Stop", "mcp:browser")).await,
        None
    );
    eventually(|| agent.sent("session/new").len() == 2).await;
    // The new one hears the title too, or its own would take that one's place.
    eventually(|| agent.sent("session/set_title").len() == 2).await;
    let titled = agent.sent("session/set_title");
    assert_eq!(titled[1]["title"], "Mine");
    assert_ne!(titled[1]["sessionId"], titled[0]["sessionId"]);
    let change = folder("Set", "file:///var");
    assert_eq!(agent.dispatch(SESSION, change).await, None);
    eventually(|| agent.sent("session/new").len() == 3).await;
    let new = &agent.sent("session/new")[2];
    assert_eq!(new["additionalDirectories"], json!(["/var"]));
    assert_eq!(new["mcpServers"].as_array().unwrap().len(), 1);
    let chat = agent.chat.clone();
    assert_eq!(agent.dispatch(&chat, turn("t1", json!({}))).await, None);
    ended_turns(&agent, 1).await;

    // The agent lost a session with a message in it: that is an error.
    let change = folder("Set", "file:///usr");
    assert_eq!(agent.dispatch(SESSION, change).await, None);
    assert_eq!(agent.dispatch(&chat, turn("t2", json!({}))).await, None);
    ended_turns(&agent, 2).await;
    let state = agent.dispatcher.chat_state(&chat).unwrap();
    let said = serde_json::to_string(&state.turns[1]).unwrap();
    assert!(said.contains("Resource not found"), "{said}");
    assert_eq!(agent.sent("session/new").len(), 3);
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
            folder("Removed", "file:///nowhere"),
            "no such working directory",
        ),
        (
            SESSION,
            folder("Set", "file://localhost/tmp"),
            "lists this folder as file:///tmp",
        ),
        (
            SESSION,
            folder("Set", "https://example.com/x"),
            "local file: URI",
        ),
        (
            &chat,
            json!({"type": "chat/workingDirectorySet", "directory": "file:///usr"}),
            "no such working directory",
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
        "message": {"text": "hi", "origin": {"kind": "user"}, "model": {"id": "huge"}}});
    for (channel, action, why) in [
        (SESSION, server("Stop", "mcp:other"), "lists no MCP server"),
        (
            SESSION,
            server("Background", "mcp:other"),
            "lists no MCP server",
        ),
        (
            SESSION,
            toggle("mcp:browser"),
            "session/mcpServerStopRequested",
        ),
        (SESSION, toggle("other"), "no customization"),
        (SESSION, offer(json!({"tools": tools})), "client's tools"),
        (
            SESSION,
            offer(json!({"customizations": [plugin[0], plugin[0]]})),
            "an id of its own",
        ),
        (
            &chat,
            turn("t1", model("huge")),
            "does not offer the model \"huge\"",
        ),
        (
            &chat,
            turn("t1", json!({"agent": {"uri": "file:///a.md"}})),
            "custom agent",
        ),
        (&chat, queued, "does not offer the model"),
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

/// ACP v2 has the same folders, in `session/new` and `session/resume`.
#[tokio::test]
async fn an_acp_v2_agent_gets_the_folders_too() {
    let profile = json!({
        "capabilities": {"session": {"additionalDirectories": {}}},
        "session": {"configOptions": []}});
    let limit = std::time::Duration::from_mins(1);
    let mut agent = CustomAgent::start_v2(MOCK_V2_AGENT, profile, json!({}), limit).await;
    let change = folder("Set", "file:///var");
    assert_eq!(agent.dispatch(SESSION, change).await, None);
    let opened = |agent: &CustomAgent| {
        let mut opened = agent.sent("session/resume");
        opened.extend(agent.sent("session/new").into_iter().skip(1));
        opened
    };
    eventually(|| opened(&agent).len() == 1).await;
    assert_eq!(
        opened(&agent)[0]["additionalDirectories"],
        json!(["/var"]),
        "{:?}",
        opened(&agent)
    );
}

/// The model can change while a message waits for its turn, and changes back for
/// it.
#[tokio::test]
async fn a_queued_message_never_goes_to_another_model_than_it_names() {
    let mut profile = reopens();
    profile["prompt_requests"] = json!([{"method": "session/request_permission", "params": {
        "toolCall": {"toolCallId": "c1", "title": "Run it", "kind": "execute", "status": "pending"},
        "options": [{"optionId": "yes", "name": "Allow", "kind": "allow_once"}]}}]);
    let mut agent = start(profile, json!({})).await;
    let chat = agent.chat.clone();
    assert_eq!(agent.dispatch(&chat, turn("t1", json!({}))).await, None);
    eventually(|| {
        let state = agent.dispatcher.chat_state(&chat).unwrap();
        let state = serde_json::to_string(&state).unwrap();
        state.contains("pending-confirmation")
    })
    .await;
    let queued = json!({"type": "chat/pendingMessageSet", "kind": "queued", "id": "q1",
        "message": {"text": "hi", "origin": {"kind": "user"}, "model": {"id": "small"}}});
    assert_eq!(agent.dispatch(&chat, queued).await, None);
    assert_eq!(agent.set(json!({"model": "large"})).await, None);
    eventually(|| agent.setting("model") == Some(json!("large"))).await;
    let yes = json!({"type": "chat/toolCallConfirmed", "turnId": "t1", "toolCallId": "c1",
        "approved": true, "confirmed": "user-action", "selectedOptionId": "yes"});
    assert_eq!(agent.dispatch(&chat, yes).await, None);
    // It asks for approval in the second one too.
    eventually(|| agent.sent("session/prompt").len() == 2).await;
    let set = agent.sent("session/set_config_option");
    let set: Vec<_> = set.iter().map(|set| set["value"].clone()).collect();
    assert_eq!(set, [json!("large"), json!("small")]);
    assert_eq!(agent.setting("model"), Some(json!("small")));
    let state = agent.dispatcher.chat_state(&chat).unwrap();
    let model = |message: &ahp_types::state::Message| message.model.as_ref().unwrap().id.clone();
    assert_eq!(model(&state.turns[0].message), "small");
    assert_eq!(model(&state.active_turn.unwrap().message), "small");
}

/// An agent names its model setting as it likes, or has none.
#[tokio::test]
async fn a_message_s_model_is_held_against_the_agent_s_own_setting() {
    let model = |id: &str| json!({"model": {"id": id}});
    let mut profile = reopens();
    profile["session"]["configOptions"][0]["id"] = json!("llm");
    profile["session"]["configOptions"][0]["category"] = json!("model");
    let mut agent = start(profile, json!({})).await;
    let chat = agent.chat.clone();
    let refused = agent.dispatch(&chat, turn("t1", model("huge"))).await;
    assert!(refused.unwrap().contains("does not offer"));
    let same = turn("t1", model("small"));
    assert_eq!(agent.dispatch(&chat, same).await, None);
    ended_turns(&agent, 1).await;
    assert_eq!(agent.sent("session/set_config_option"), Vec::<Value>::new());
    let other = turn("t2", model("large"));
    assert_eq!(agent.dispatch(&chat, other).await, None);
    ended_turns(&agent, 2).await;
    let set = &agent.sent("session/set_config_option")[0];
    assert_eq!(
        (&set["configId"], &set["value"]),
        (&json!("llm"), &json!("large"))
    );

    let mut profile = reopens();
    profile["session"]["configOptions"] = json!([]);
    let mut agent = start(profile, json!({})).await;
    let chat = agent.chat.clone();
    let refused = agent.dispatch(&chat, turn("t1", model("small"))).await;
    assert!(refused.unwrap().contains("has no model setting"));
}

/// What `session/load` said the agent's folders are besides its first, each time.
fn loaded_folders(agent: &CustomAgent) -> Vec<Value> {
    let loads = agent.sent("session/load");
    let folders = loads
        .iter()
        .map(|load| load["additionalDirectories"].clone());
    folders.collect()
}

#[tokio::test]
async fn a_chat_works_in_the_folders_it_chooses() {
    let mut agent = start(reopens(), json!({})).await;
    let chat = agent.chat.clone();
    let own = |kind: &str, folder: &str| json!({"type": format!("chat/workingDirectory{kind}"), "directory": folder});
    for more in ["file:///usr", "file:///var"] {
        assert_eq!(agent.dispatch(SESSION, folder("Set", more)).await, None);
    }
    eventually(|| loaded_folders(&agent).last() == Some(&json!(["/usr", "/var"]))).await;
    // The agent stays in its first folder, so a choice begins with it.
    let refused = agent.dispatch(&chat, own("Set", "file:///var")).await;
    assert!(refused.unwrap().contains("choose that folder first"));
    assert_eq!(agent.dispatch(&chat, own("Set", "file:///tmp")).await, None);
    eventually(|| agent.sent("session/load").len() == 3).await;
    assert!(
        loaded_folders(&agent)[2]
            .as_array()
            .is_none_or(Vec::is_empty)
    );
    assert_eq!(agent.dispatch(&chat, own("Set", "file:///var")).await, None);
    eventually(|| loaded_folders(&agent).last() == Some(&json!(["/var"]))).await;
    let refused = agent.dispatch(&chat, own("Removed", "file:///tmp")).await;
    assert!(refused.unwrap().contains("runs in this folder"));

    // A folder the session gets is not the chat's, and one it loses is.
    let loads = agent.sent("session/load").len();
    assert_eq!(
        agent.dispatch(SESSION, folder("Set", "file:///etc")).await,
        None
    );
    assert_eq!(
        agent
            .dispatch(SESSION, folder("Removed", "file:///var"))
            .await,
        None
    );
    eventually(|| agent.sent("session/load").len() == loads + 1).await;
    assert!(
        loaded_folders(&agent)[loads]
            .as_array()
            .is_none_or(Vec::is_empty)
    );
    let state = agent.dispatcher.chat_state(&chat).unwrap();
    assert_eq!(state.working_directories.unwrap(), ["file:///tmp"]);
    let state = agent.dispatcher.session_state(SESSION).unwrap();
    assert_eq!(
        state.working_directories.unwrap(),
        ["file:///tmp", "file:///usr", "file:///etc"]
    );
}

/// An agent that calls the tools a message names.
fn uses_tools() -> Value {
    let mut profile = reopens();
    profile["initialize"]["agentCapabilities"]["mcpCapabilities"] = json!({"acp": true});
    profile["client_tools"] = json!(true);
    profile
}

fn offer(client: Value) -> Value {
    let mut offered = json!({"clientId": "c1", "tools": []});
    for (key, value) in client.as_object().unwrap() {
        offered[key] = value.clone();
    }
    json!({"type": "session/activeClientSet", "activeClient": offered})
}

fn says(id: &str, text: &str) -> Value {
    turn(id, json!({"text": text}))
}

/// The chat's words and calls so far.
fn shown(agent: &CustomAgent) -> String {
    let state = agent.dispatcher.chat_state(&agent.chat).unwrap();
    serde_json::to_string(&json!([state.active_turn, state.turns])).unwrap()
}

#[tokio::test]
async fn a_tool_of_a_client_that_leaves_fails_and_the_turn_goes_on() {
    let mut agent = start(uses_tools(), json!({})).await;
    let chat = agent.chat.clone();
    let look = json!({"tools": [{"name": "look", "inputSchema": {"type": "object"}}]});
    assert_eq!(agent.dispatch(SESSION, offer(look)).await, None);
    assert_eq!(agent.dispatch(&chat, says("t1", "look")).await, None);
    eventually(|| shown(&agent).contains("\"status\":\"running\"")).await;
    let left = json!({"type": "session/activeClientRemoved", "clientId": "c1"});
    assert_eq!(agent.dispatch(SESSION, left).await, None);
    ended_turns(&agent, 1).await;
    let said = shown(&agent);
    assert!(
        said.contains("All done.") && !said.contains("\"running\""),
        "{said}"
    );
}

#[tokio::test]
async fn an_agent_that_takes_no_plugins_says_so_on_a_clients() {
    let mut agent = start(reopens(), json!({})).await;
    let plugin = json!({"customizations": [
        {"type": "plugin", "id": "p", "uri": "virtual://c1/p", "name": "P"}]});
    assert_eq!(agent.dispatch(SESSION, offer(plugin)).await, None);
    let listed = |agent: &CustomAgent| {
        let state = agent.dispatcher.session_state(SESSION).unwrap();
        serde_json::to_value(&state.customizations).unwrap()
    };
    let now = listed(&agent);
    assert_eq!(now[0]["id"], "p", "{now}");
    assert_eq!(now[0]["clientId"], "c1", "{now}");
    assert_eq!(now[0]["load"]["kind"], "error", "{now}");
    let off = json!([{"kind": "session", "enabled": false}]);
    let toggle = json!({"type": "session/customizationToggled", "id": "p", "enablement": off});
    assert_eq!(agent.dispatch(SESSION, toggle).await, None);
    // It stays off when the client brings it again, and goes with its client.
    let again = json!({"tools": [], "customizations": [
        {"type": "plugin", "id": "p", "uri": "virtual://c1/p2", "name": "P"}]});
    assert_eq!(agent.dispatch(SESSION, offer(again)).await, None);
    assert_eq!(listed(&agent)[0]["enablement"], off);
    let left = json!({"type": "session/activeClientRemoved", "clientId": "c1"});
    assert_eq!(agent.dispatch(SESSION, left).await, None);
    assert!(listed(&agent).as_array().is_none_or(Vec::is_empty));
}

#[cfg(unix)]
#[tokio::test]
async fn an_artifact_is_read_at_an_address_of_its_own() {
    let name = format!("labby-artifact-{}.html", uuid::Uuid::new_v4());
    let file = std::path::Path::new("/tmp").join(&name);
    std::fs::write(&file, "<p>one</p>").unwrap();
    let mut profile = uses_tools();
    profile["tool_arguments"] = json!({"show_artifact": {"path": name, "status": "Draft"}});
    let mut agent = start(profile, json!({})).await;
    let chat = agent.chat.clone();
    let mut addresses = Vec::new();
    for turn in ["t1", "t2"] {
        assert_eq!(
            agent.dispatch(&chat, says(turn, "show_artifact")).await,
            None
        );
        ended_turns(&agent, addresses.len() + 1).await;
        let state = agent.dispatcher.chat_state(&chat).unwrap();
        let listed = state.canvases.unwrap();
        assert_eq!(listed.len(), 1);
        let canvas = agent
            .call("subscribe", json!({"channel": listed[0].resource}))
            .await;
        let canvas = canvas["result"]["snapshot"]["state"].clone();
        assert_eq!(canvas["title"], name.as_str(), "{canvas}");
        assert_eq!(canvas["status"], "Draft", "{canvas}");
        assert!(!canvas.to_string().contains("/tmp"), "{canvas}");
        addresses.push(canvas["uri"].as_str().unwrap().to_owned());
    }
    let read = async |agent: &mut CustomAgent, address: &str| {
        let params = json!({"channel": "ahp-root://", "uri": address});
        agent.call("resourceRead", params).await
    };
    // The first version's address is over.
    let old = read(&mut agent, &addresses[0]).await;
    assert!(old["error"].is_object(), "{old}");
    let now = read(&mut agent, &addresses[1]).await;
    assert_eq!(now["result"]["data"], "<p>one</p>", "{now}");
    assert_eq!(now["result"]["contentType"], "text/html", "{now}");

    std::fs::remove_file(&file).unwrap();
    let gone = read(&mut agent, &addresses[1]).await;
    assert!(gone["error"].is_object(), "{gone}");
    let state = agent.dispatcher.chat_state(&chat).unwrap();
    let canvas = state.canvases.unwrap()[0].resource.clone();
    let canvas = agent.call("subscribe", json!({"channel": canvas})).await;
    let canvas = &canvas["result"]["snapshot"]["state"];
    assert!(
        canvas["title"].is_string() && canvas.get("uri").is_none(),
        "{canvas}"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn an_artifact_outside_the_sessions_folders_is_not_shown() {
    let link = std::path::Path::new("/tmp").join(format!("labby-link-{}", uuid::Uuid::new_v4()));
    std::os::unix::fs::symlink("/etc/hostname", &link).unwrap();
    for path in [
        "/etc/hostname",
        "../etc/hostname",
        link.to_str().unwrap(),
        "",
        ".",
    ] {
        let mut profile = uses_tools();
        profile["tool_arguments"] = json!({"show_artifact": {"path": path}});
        let mut agent = start(profile, json!({})).await;
        let chat = agent.chat.clone();
        assert_eq!(
            agent.dispatch(&chat, says("t1", "show_artifact")).await,
            None
        );
        ended_turns(&agent, 1).await;
        let state = agent.dispatcher.chat_state(&chat).unwrap();
        assert_eq!(state.canvases, None, "{path}");
    }
    std::fs::remove_file(link).unwrap();
}

fn looks() -> Value {
    offer(json!({"tools": [{"name": "look", "inputSchema": {"type": "object"}}]}))
}

async fn runs(agent: &CustomAgent) {
    eventually(|| shown(agent).contains("\"status\":\"running\"")).await;
}

#[tokio::test]
async fn a_stopped_turn_ends_the_call_of_a_clients_tool() {
    let mut agent = start(uses_tools(), json!({})).await;
    let chat = agent.chat.clone();
    assert_eq!(agent.dispatch(SESSION, looks()).await, None);
    assert_eq!(agent.dispatch(&chat, says("t1", "look")).await, None);
    runs(&agent).await;
    let stop = json!({"type": "chat/turnCancelled", "turnId": "t1", "duration": 1});
    assert_eq!(agent.dispatch(&chat, stop).await, None);
    ended_turns(&agent, 1).await;
    // The next message is answered, and its call is a new one.
    assert_eq!(agent.dispatch(&chat, says("t2", "look")).await, None);
    runs(&agent).await;
    let state = agent.dispatcher.chat_state(&chat).unwrap();
    let parts = serde_json::to_value(state.active_turn.unwrap().response_parts).unwrap();
    let call = parts.as_array().unwrap().iter();
    let mut call = call.filter(|part| part["toolCall"]["status"] == "running");
    let id = call.next().unwrap()["toolCall"]["toolCallId"].clone();
    let done = json!({"type": "chat/toolCallComplete", "turnId": "t2", "toolCallId": id,
        "result": {"success": true, "pastTenseMessage": "Looked",
            "content": [{"type": "text", "text": "a heron"}]}});
    assert_eq!(agent.dispatch(&chat, done.clone()).await, None);
    // A second result is too late.
    assert!(agent.dispatch(&chat, done).await.is_some());
    ended_turns(&agent, 2).await;
    let state = agent.dispatcher.chat_state(&chat).unwrap();
    let turn = serde_json::to_string(&state.turns[1]).unwrap();
    assert!(
        turn.contains("a heron") && turn.contains("All done."),
        "{turn}"
    );
}

#[tokio::test]
async fn a_chat_shows_a_limited_number_of_artifacts() {
    let folder = tempfile::tempdir_in("/tmp").unwrap();
    let mut agent = start(uses_tools(), json!({})).await;
    for number in 0..20 {
        let file = folder.path().join(format!("{number}.txt"));
        std::fs::write(&file, "x").unwrap();
        let asked = json!({"arguments": {"path": file}});
        let answer = crate::host::canvases::show(&agent.dispatcher, SESSION, None, &asked).await;
        assert_eq!(answer["isError"], false, "{answer}");
    }
    let state = agent.dispatcher.chat_state(&agent.chat).unwrap();
    let listed = state.canvases.unwrap();
    assert_eq!(listed.len(), 16);
    let last = agent
        .call("subscribe", json!({"channel": listed[15].resource}))
        .await;
    assert!(last.to_string().contains("19.txt"), "{last}");
}

/// The calls in the chat's last turn: id, status and the client that runs it.
fn calls(agent: &CustomAgent) -> Vec<(String, String, String)> {
    let state = agent.dispatcher.chat_state(&agent.chat).unwrap();
    let parts = match (&state.active_turn, state.turns.last()) {
        (Some(turn), _) => json!(turn.response_parts),
        (None, Some(turn)) => json!(turn.response_parts),
        (None, None) => json!([]),
    };
    let calls = parts
        .as_array()
        .unwrap()
        .iter()
        .map(|part| &part["toolCall"]);
    let text = |value: &Value| value.as_str().unwrap_or_default().to_owned();
    calls
        .filter(|call| call.is_object())
        .map(|call| {
            (
                text(&call["toolCallId"]),
                text(&call["status"]),
                text(&call["contributor"]["clientId"]),
            )
        })
        .collect()
}

fn asks_first() -> Value {
    let mut profile = uses_tools();
    profile["asks_first"] = json!(true);
    profile
}

fn approves(call: &str) -> Value {
    json!({"type": "chat/toolCallConfirmed", "turnId": "t1", "toolCallId": call,
        "approved": true, "confirmed": "user-action", "selectedOptionId": "yes"})
}

/// The person approves a tool of the laptop, which leaves. The phone lends one
/// of the same name.
#[tokio::test]
async fn an_approved_call_never_goes_to_another_clients_tool() {
    let mut agent = start(asks_first(), json!({})).await;
    let chat = agent.chat.clone();
    assert_eq!(agent.dispatch(SESSION, looks()).await, None);
    let phone = json!({"type": "session/activeClientSet", "activeClient": {"clientId": "phone",
        "tools": [{"name": "look", "inputSchema": {"type": "object"}}]}});
    let phone = serde_json::from_value(phone).unwrap();
    agent.dispatcher.dispatch(SESSION, phone).unwrap();
    assert_eq!(agent.dispatch(&chat, says("t1", "look")).await, None);
    eventually(|| shown(&agent).contains("pending-confirmation")).await;
    let asked = calls(&agent);
    assert_eq!(asked[0].2, "c1", "{asked:?}");
    let left = json!({"type": "session/activeClientRemoved", "clientId": "c1"});
    assert_eq!(agent.dispatch(SESSION, left).await, None);
    assert_eq!(agent.dispatch(&chat, approves(&asked[0].0)).await, None);
    eventually(|| {
        let called = agent.sent("mcp/message").len();
        called > 0 || calls(&agent).len() > 1 || calls(&agent)[0].1 == "completed"
    })
    .await;
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    let now = calls(&agent);
    assert_eq!(now.len(), 1, "{now:?}");
    assert_eq!(now[0].2, "c1", "{now:?}");
    // The agent hears that nobody has the tool, and the call ends.
    ended_turns(&agent, 1).await;
    assert_eq!(calls(&agent)[0].1, "completed");
}

/// ACP's `toolCallId` is optional in `mcp/message`. A client runs
/// its tool as soon as the approved call runs, so there must not be a second.
#[tokio::test]
async fn an_approved_call_runs_once_when_the_agent_does_not_name_it() {
    let mut profile = asks_first();
    profile["unnamed_calls"] = json!(true);
    let mut agent = start(profile, json!({})).await;
    let chat = agent.chat.clone();
    assert_eq!(agent.dispatch(SESSION, looks()).await, None);
    assert_eq!(agent.dispatch(&chat, says("t1", "look")).await, None);
    eventually(|| shown(&agent).contains("pending-confirmation")).await;
    let asked = calls(&agent);
    assert_eq!(agent.dispatch(&chat, approves(&asked[0].0)).await, None);
    tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    let running = calls(&agent);
    let running: Vec<_> = running.iter().filter(|call| call.1 == "running").collect();
    assert_eq!(running.len(), 1, "{running:?}");
}

/// The question is open, and the agent calls the tool all the same.
#[tokio::test]
async fn a_call_waits_for_the_answer_to_its_question() {
    let mut profile = asks_first();
    profile["impatient"] = json!(true);
    let mut agent = start(profile, json!({})).await;
    let chat = agent.chat.clone();
    assert_eq!(agent.dispatch(SESSION, looks()).await, None);
    assert_eq!(agent.dispatch(&chat, says("t1", "look")).await, None);
    eventually(|| !calls(&agent).is_empty()).await;
    tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    let now = calls(&agent);
    assert!(now.iter().all(|call| call.1 != "running"), "{now:?}");
}

/// The chat was taken out of a folder; its copy is not back in it.
#[tokio::test]
async fn a_forked_session_keeps_out_of_the_folders_its_chat_left() {
    let mut profile = reopens();
    profile["initialize"]["agentCapabilities"]["sessionCapabilities"]["fork"] = json!({});
    profile["on"] = json!({"session/fork": {"result": {"sessionId": "s-9"}}});
    let mut agent = start(profile, json!({})).await;
    let chat = agent.chat.clone();
    assert_eq!(
        agent.dispatch(SESSION, folder("Set", "file:///var")).await,
        None
    );
    eventually(|| agent.sent("session/load").len() == 1).await;
    let own = json!({"type": "chat/workingDirectorySet", "directory": "file:///tmp"});
    assert_eq!(agent.dispatch(&chat, own).await, None);
    eventually(|| agent.sent("session/load").len() == 2).await;
    assert_eq!(agent.dispatch(&chat, turn("t1", json!({}))).await, None);
    ended_turns(&agent, 1).await;
    let made = agent
        .call(
            "createSession",
            json!({"channel": "ahp-session:/copy", "provider": "helper",
                "_meta": {"acp": {"fork": {"session": SESSION}}}}),
        )
        .await;
    assert!(made.get("error").is_none(), "{made}");
    eventually(|| agent.sent("session/fork").len() == 1).await;
    let fork = &agent.sent("session/fork")[0];
    assert!(
        fork["additionalDirectories"]
            .as_array()
            .is_none_or(Vec::is_empty),
        "{fork}"
    );
}

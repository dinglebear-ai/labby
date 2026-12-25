//! The scripted ACP agents the cases talk to: the fake agents of
//! `labby-agent-host`'s own tests, one profile for each kind of behavior.
//! They answer at once, so the test waits for nothing but Labby.

use std::path::Path;

use serde_json::{Value, json};

const V1: &str = include_str!("../../../labby-agent-host/src/provider/mock_acp_agent.py");
const V2: &str = include_str!("../../../labby-agent-host/src/provider/mock_acp_v2_agent.py");

/// What `talker` says in every turn.
pub(crate) const REPLY: &str = "a conforming reply";

/// The file `rewinder` waits for before it starts a session.
pub(crate) const GO: &str = "go";

/// Labby's config: every agent below, and the ACP version the last two speak.
pub(crate) fn config(scripts: &Path, transcripts: &Path) -> Result<String, String> {
    std::fs::write(scripts.join("v1.py"), V1).map_err(super::peer::text)?;
    std::fs::write(scripts.join("v2.py"), V2).map_err(super::peer::text)?;
    let once = scripts.join("crashed").display().to_string();
    let go = transcripts.join(GO).display().to_string();
    let mut host = json!({"acp_v2": true});
    for (name, script, profile) in [
        ("talker", "v1.py", talker()),
        ("asker", "v1.py", asker()),
        ("holder", "v1.py", json!({"hold_turn": true})),
        // The sessions of an agent share its process, and there a cancel ends the
        // newest turn, whosever it is. So the run that is cancelled has its own.
        ("runner", "v1.py", json!({"hold_turn": true})),
        ("locked", "v1.py", locked()),
        ("planner", "v1.py", planner()),
        ("crasher", "v2.py", crasher(&once)),
        ("rewinder", "v2.py", rewinder(&go)),
    ] {
        host[name] = json!({
            "command": "python3",
            "args": [scripts.join(script)],
            "env": {
                "MOCK_ACP_PROFILE": profile.to_string(),
                "MOCK_ACP_TRANSCRIPT": transcripts.join(name),
            },
        });
    }
    host["locked"]["sign_in"] = json!({
        "resource": "https://agent.example",
        "env": "LOCKED_AGENT_TOKEN",
        "authorization_servers": ["https://login.example"],
    });
    toml::to_string(&json!({"agent_host": host})).map_err(super::peer::text)
}

/// Answers every message, and has a mode, settings and a command.
fn talker() -> Value {
    let settings = json!({
        "modes": {"currentModeId": "ask", "availableModes": [
            {"id": "ask", "name": "Ask"}, {"id": "code", "name": "Code"}]},
        "configOptions": [{"id": "model", "name": "Model", "type": "select",
            "currentValue": "small", "options": [
                {"value": "small", "name": "Small"}, {"value": "large", "name": "Large"}]}],
    });
    json!({
        "initialize": {"protocolVersion": 1, "agentCapabilities": {
            "loadSession": true, "mcpCapabilities": {"http": true, "acp": true},
            "sessionCapabilities": {"additionalDirectories": {}}}},
        "session": settings,
        "client_tools": true,
        "tool_arguments": {"show_artifact": {"path": "changed.txt", "title": "The change"}},
        // It lists them again when it opens the session again, as real agents do.
        "on": {"session/load": {"result": settings}},
        "prompt_notifications": [
            update(json!({"sessionUpdate": "available_commands_update", "availableCommands": [
                {"name": "plan", "description": "Plan the work"}]})),
            update(json!({"sessionUpdate": "agent_message_chunk",
                "content": {"type": "text", "text": REPLY}})),
        ],
    })
}

/// Says what a new session offers without starting one. No case starts one.
fn planner() -> Value {
    json!({
        "initialize": {"protocolVersion": 1, "agentCapabilities": {
            "sessionCapabilities": {"options": {}}}},
        "on": {"session/options": {"result": {"configOptions": [
            {"id": "model", "name": "Model", "type": "select", "currentValue": "deep",
                "options": [{"value": "deep", "name": "Deep"}, {"value": "quick", "name": "Quick"}]}]}}},
    })
}

/// Asks to run two tools and to fill in two forms before it ends a turn.
fn asker() -> Value {
    let permission = |call: &str| {
        json!({"method": "session/request_permission", "params": {
            "toolCall": {"toolCallId": call, "title": call, "kind": "execute", "status": "pending"},
            "options": [
                {"optionId": "yes", "name": "Allow", "kind": "allow_once"},
                {"optionId": "no", "name": "Reject", "kind": "reject_once"}],
        }})
    };
    let form = |field: &str| {
        json!({"method": "elicitation/create", "params": {
            "mode": "form", "message": format!("Your {field}?"),
            "requestedSchema": {"type": "object", "required": [field],
                "properties": {field: {"type": "string"}}},
        }})
    };
    json!({"prompt_requests": [
        permission("allowed"), permission("denied"), form("color"), form("shape")]})
}

/// Wants a sign-in before it answers anything.
fn locked() -> Value {
    json!({"on": {"session/prompt": {
        "error": {"code": -32000, "message": "Authentication required"}}}})
}

/// Stops in the middle of its first turn, and answers from then on.
fn crasher(once: &str) -> Value {
    json!({
        "capabilities": {"session": {"resume": {}}},
        "prompts": [[["once", once, [["exit"]]], ["answer", "u1"],
            state("running"), says("m1"), state("idle")]],
    })
}

/// Starts once it is told to, with a setting. Goes back to before its second
/// message, only forks before its first, and offers neither later.
fn rewinder(go: &str) -> Value {
    let exchange = |n: usize| {
        let (asked, said) = (format!("u{n}"), format!("m{n}"));
        let taken = if n == 1 { "fork" } else { "rewind" };
        json!([["answer", asked], state("running"),
            ["update", {"sessionUpdate": "user_message", "messageId": asked,
                "content": [{"type": "text", "text": asked}]}],
            ["update", {"sessionUpdate": "cursor_update", "cursorId": format!("c{n}"),
                "capabilities": {taken: {}},
                "anchor": {"type": "user_message", "messageId": asked, "position": "before"}}],
            says(&said), state("idle")])
    };
    let settings = json!([{"configId": "speed", "name": "Speed",
        "type": "select", "currentValue": "slow", "options": [
            {"value": "slow", "name": "Slow"}, {"value": "fast", "name": "Fast"}]}]);
    json!({
        "capabilities": {"session": {"fork": {}}},
        "setup": {"configOptions": settings},
        "prompts": [exchange(1), exchange(2)],
        "prompt": [["answer", "later"], state("running"), says("m3"), state("idle")],
        "on": {
            "session/fork": {"result": {"sessionId": "s-2", "configOptions": settings}},
            "session/new": {"steps": [["wait_file", go]], "result": {
                "sessionId": "s-1", "configOptions": settings}},
            "session/rewind": {"steps": [
                ["update", {"sessionUpdate": "session_rewound", "cursorId": "c2"}]]},
        },
    })
}

fn update(update: Value) -> Value {
    json!({"method": "session/update", "params": {"update": update}})
}

fn state(state: &str) -> Value {
    json!(["update", {"sessionUpdate": "state_update", "state": state, "stopReason": "end_turn"}])
}

fn says(id: &str) -> Value {
    json!(["update", {"sessionUpdate": "agent_message_chunk", "messageId": id,
        "content": {"type": "text", "text": id}}])
}

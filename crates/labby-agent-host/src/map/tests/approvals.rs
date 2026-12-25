//! Tool calls the host approves because a session's client asked for it.

use super::*;

const SESSION: &str = "ahp-session:/s1";

struct Tokens;

impl crate::mcp_token::McpTokens for Tokens {
    fn issue(&self, _: &OwnerId, _: &SessionId) -> std::result::Result<crate::McpEndpoint, String> {
        Ok(crate::McpEndpoint {
            name: "labby".into(),
            url: "https://labby.example/mcp".into(),
            bearer: crate::SecretValue::new("made-up"),
        })
    }
    fn revoke(&self, _: &SessionId) {}
}

/// Codex's modes, in `mode`.
fn codex_in(mode: &str) -> Value {
    json!({"options": [
        {"id": "mode", "category": "mode", "name": "Mode", "type": "select", "currentValue": mode,
            "options": [{"value": "read-only", "name": "R"}, {"value": "workspace-write", "name": "W"}]},
        {"id": "collaboration_mode", "category": "collaboration_mode", "name": "C", "type": "select",
            "currentValue": "default", "options": [{"value": "default", "name": "D"}, {"value": "plan", "name": "P"}]},
    ]})
}

/// A Codex session in `mode` with turn `t1` running, created with `acp`.
async fn codex(mode: &str, acp: Value) -> Fixture {
    let mut f = Fixture::build(Store::default()).await;
    f.host.set_mcp_tokens(Arc::new(Tokens));
    let options = codex_in(mode);
    f.adapter.answer(
        "start",
        json!({"sessionId": "acp-s1", "configOptions": options["options"]}),
    );
    f.adapter.answer("session/set_config_option", options);
    let created = f
        .call(
            "createSession",
            json!({"channel": SESSION, "provider": "codex", "workingDirectories": ["file:///tmp/work"],
                "_meta": {"acp": acp}}),
        )
        .await;
    assert!(created.get("error").is_none(), "{created}");
    f.eventually(|f| f.setting("mode") == mode).await;
    f.watch().await;
    // Its end would come between the settings changes' answers.
    f.adapter.hold_prompts();
    f.start_turn("t1").await;
    f
}

fn approving() -> Value {
    json!({"approveMcpServers": ["labby"]})
}

fn mcp_call(id: &str, server: &str) -> Value {
    json!({"sessionUpdate": "tool_call", "toolCallId": id, "title": "mcp.codemode", "kind": "execute",
        "status": "pending", "rawInput": {"server": server, "tool": "codemode", "arguments": {}},
        "_meta": {"is_mcp_tool_call": true}})
}

/// Codex's question about a call, as codex-acp 2.18.0 sends it.
fn question(session: &str, call: &str) -> Value {
    json!({"sessionId": session, "toolCall": {"toolCallId": call, "kind": "execute", "status": "pending"},
    "_meta": {"is_mcp_tool_approval": true},
    "options": [
        {"optionId": "allow_always", "name": "Always allow", "kind": "allow_always"},
        {"optionId": "allow_once", "name": "Allow", "kind": "allow_once"},
        {"optionId": "cancel", "name": "Cancel", "kind": "reject_once"},
    ]})
}

async fn asks(f: &Fixture, id: i64, params: Value) {
    f.ask(id, "session/request_permission", params).await;
}

fn once(id: i64) -> Value {
    json!({"id": id, "outcome": {"outcome": {"outcome": "selected", "optionId": "allow_once"}}})
}

fn calls_in(chat: &ChatState) -> Vec<Value> {
    let turn = chat.active_turn.as_ref().unwrap();
    tool_states(&turn.response_parts)
        .iter()
        .map(|state| serde_json::to_value(state).unwrap())
        .collect()
}

/// The call waits for a client and the agent got no answer.
fn waits(f: &Fixture, call: usize) {
    assert_eq!(
        calls_in(&f.chat_state())[call]["status"],
        "pending-confirmation"
    );
    assert_eq!(f.adapter.calls("respond"), Vec::<Value>::new());
}

#[tokio::test]
async fn an_approved_servers_call_runs_with_no_client_connected() {
    let mut f = codex("workspace-write", approving()).await;
    f.conn = f.host.connect(OwnerId::new("alice"));
    f.update(mcp_call("c1", "labby")).await;
    asks(&f, 7, question("acp-s1", "c1")).await;
    assert_eq!(f.adapter.calls("respond"), [once(7)]);
    let calls = calls_in(&f.chat_state());
    assert_eq!(calls[0]["status"], "running");
    assert_eq!(calls[0]["confirmed"], "setting");

    f.update(
        json!({"sessionUpdate": "tool_call_update", "toolCallId": "c1", "status": "completed",
        "rawOutput": {"ok": true}}),
    )
    .await;
    let calls = calls_in(&f.chat_state());
    assert_eq!(calls[0]["status"], "completed");
    assert_eq!(calls[0]["confirmed"], "setting");
}

#[tokio::test]
async fn a_client_that_did_not_ask_is_still_asked() {
    let f = codex("workspace-write", json!({})).await;
    f.update(mcp_call("c1", "labby")).await;
    asks(&f, 7, question("acp-s1", "c1")).await;
    waits(&f, 0);
}

#[tokio::test]
async fn only_tool_calls_of_labbys_own_server_are_approved() {
    let f = codex("workspace-write", approving()).await;
    f.update(mcp_call("c1", "github")).await;
    asks(&f, 1, question("acp-s1", "c1")).await;
    waits(&f, 0);
    // A command that only looks like a call to the server.
    let mut command = mcp_call("c2", "labby");
    command["_meta"] = json!({});
    f.update(command).await;
    asks(&f, 2, question("acp-s1", "c2")).await;
    waits(&f, 1);
    // The server's own question, not whether its tool may run.
    f.update(mcp_call("c3", "labby")).await;
    let mut own = question("acp-s1", "c3");
    own["_meta"] = json!({});
    asks(&f, 3, own).await;
    waits(&f, 2);
    // No way to allow just this one.
    f.update(mcp_call("c4", "labby")).await;
    let mut lasting = question("acp-s1", "c4");
    lasting["options"].as_array_mut().unwrap().remove(1);
    asks(&f, 4, lasting).await;
    waits(&f, 3);
}

#[tokio::test]
async fn a_question_codex_ties_to_no_call_is_approved_by_its_server() {
    let f = codex("workspace-write", approving()).await;
    let standalone = |call: &str, server: &str| {
        let mut asked = question("acp-s1", call);
        asked["toolCall"]["title"] = json!("MCP tool call approval");
        asked["toolCall"]["rawInput"] = json!({"serverName": server, "description": "Allow?"});
        asked
    };
    asks(&f, 1, standalone("e1", "github")).await;
    waits(&f, 0);
    asks(&f, 2, standalone("e2", "labby")).await;
    assert_eq!(f.adapter.calls("respond"), [once(2)]);
}

#[tokio::test]
async fn nothing_is_approved_while_the_session_only_reads_or_plans() {
    let mut f = codex("read-only", approving()).await;
    f.update(mcp_call("c1", "labby")).await;
    asks(&f, 1, question("acp-s1", "c1")).await;
    waits(&f, 0);

    let mut f2 = codex("workspace-write", approving()).await;
    f2.change(json!({"collaboration_mode": "plan"})).await;
    f2.update(mcp_call("c1", "labby")).await;
    asks(&f2, 1, question("acp-s1", "c1")).await;
    waits(&f2, 0);

    // Back in a mode that may write, the next call goes through.
    f.change(json!({"mode": "workspace-write"})).await;
    f.update(mcp_call("c2", "labby")).await;
    asks(&f, 2, question("acp-s1", "c2")).await;
    assert_eq!(f.adapter.calls("respond"), [once(2)]);
}

#[tokio::test]
async fn a_change_to_read_only_counts_before_the_agent_took_it() {
    let mut f = codex("workspace-write", approving()).await;
    f.adapter.hold_config(true);
    f.dispatch_on(
        SESSION,
        json!({"type": "session/configChanged", "config": {"mode": "read-only"}}),
    )
    .await;
    f.eventually(|f| f.adapter.calls("session/set_config_option").len() == 1)
        .await;
    f.update(mcp_call("c1", "labby")).await;
    asks(&f, 1, question("acp-s1", "c1")).await;
    waits(&f, 0);
}

#[tokio::test]
async fn a_subagents_call_is_approved_too() {
    let f = codex("workspace-write", approving()).await;
    announce(&f, "sub-1", json!({"state": {"state": "running"}})).await;
    from_child(&f, "sub-1", mcp_call("c1", "labby")).await;
    asks(&f, 7, question("sub-1", "c1")).await;
    assert_eq!(f.adapter.calls("respond"), [once(7)]);
    assert_eq!(calls_in(&worker(&f))[0]["confirmed"], "setting");
}

#[tokio::test]
async fn a_cancelled_turns_call_is_not_approved() {
    let mut f = codex("workspace-write", approving()).await;
    f.update(mcp_call("c1", "labby")).await;
    f.dispatch(json!({"type": "chat/turnCancelled", "turnId": "t1", "duration": 1}))
        .await;
    f.eventually(|f| f.adapter.calls("session/cancel").len() == 1)
        .await;
    asks(&f, 7, question("acp-s1", "c1")).await;
    f.eventually(|f| f.adapter.calls("respond").len() == 1)
        .await;
    assert_eq!(
        f.adapter.calls("respond")[0]["outcome"],
        json!({"outcome": {"outcome": "cancelled"}})
    );
}

/// Codex offers the permission profiles of its configuration as modes,
/// such as `permission-profile:reviewer`, which can extend `:read-only`.
#[tokio::test]
async fn a_permission_profile_labby_does_not_know_is_not_approved() {
    let f = codex("permission-profile:reviewer", approving()).await;
    f.update(mcp_call("c1", "labby")).await;
    asks(&f, 1, question("acp-s1", "c1")).await;
    waits(&f, 0);
}

/// A client's change shows in the state before the session's queue
/// gets to it.
#[tokio::test]
async fn read_only_counts_as_soon_as_the_state_shows_it() {
    let f = codex("workspace-write", approving()).await;
    f.update(mcp_call("c1", "labby")).await;
    let change = json!({"channel": SESSION, "clientSeq": 90,
        "action": {"type": "session/configChanged", "config": {"mode": "read-only"}}});
    f.conn
        .inbound
        .send(json!({"jsonrpc": "2.0", "method": "dispatchAction", "params": change}).to_string())
        .await
        .unwrap();
    for _ in 0..1000 {
        if f.setting("mode") == "read-only" {
            break;
        }
        tokio::task::yield_now().await;
    }
    assert_eq!(f.setting("mode"), "read-only");
    asks(&f, 1, question("acp-s1", "c1")).await;
    waits(&f, 0);
}

/// What Labby approved for a client shows in its log, by server and tool.
#[tokio::test]
async fn an_approval_is_in_the_log() {
    let log = crate::test_log::TestLog::start();
    let f = codex("workspace-write", approving()).await;
    let mut call = mcp_call("c1", "labby");
    call["rawInput"]["arguments"] = json!({"code": "made-up-argument"});
    f.update(call).await;
    asks(&f, 7, question("acp-s1", "c1")).await;
    log.line(&[
        "INFO",
        "approved an MCP",
        "session=s1",
        "\"labby\"",
        "codemode",
    ]);
    assert!(!log.text().contains("made-up-argument"), "{}", log.text());
}

#[tokio::test]
async fn an_approval_that_does_not_arrive_is_in_the_log() {
    let log = crate::test_log::TestLog::start();
    let f = codex("workspace-write", approving()).await;
    f.adapter.answer("respond", json!("broken pipe"));
    f.update(mcp_call("c1", "labby")).await;
    asks(&f, 7, question("acp-s1", "c1")).await;
    log.line(&[
        "WARN",
        "not delivered",
        "session=s1",
        "codemode",
        "broken pipe",
    ]);
}

/// The agent waits for this answer, so the stop would never end.
#[tokio::test]
async fn an_answer_after_a_stop_that_does_not_arrive_is_in_the_log() {
    let log = crate::test_log::TestLog::start();
    let mut f = codex("workspace-write", approving()).await;
    f.adapter.answer("respond", json!("broken pipe"));
    f.update(mcp_call("c1", "labby")).await;
    f.dispatch(json!({"type": "chat/turnCancelled", "turnId": "t1", "duration": 1}))
        .await;
    f.eventually(|f| f.adapter.calls("session/cancel").len() == 1)
        .await;
    asks(&f, 7, question("acp-s1", "c1")).await;
    f.eventually(|_| log.text().contains("a stopped turn"))
        .await;
    log.line(&["WARN", "a stopped turn", "session=s1", "broken pipe"]);
}

#[tokio::test]
async fn the_replies_a_shutdown_ends_are_in_the_log() {
    let log = crate::test_log::TestLog::start();
    let f = codex("workspace-write", approving()).await;
    f.host.dispatcher().end_sessions().await;
    log.line(&["INFO", "Labby is stopping", "replies=1", "s1"]);
}

//! ACP v2: the host against a scripted v2 agent (`mock_acp_v2_agent.py`), v1
//! agents that are offered v2, and the translation itself.

use agent_client_protocol::v2::schema as acp;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use tokio::sync::{mpsc, oneshot};

use super::conformance_tests::{
    CustomAgent, MOCK_AGENT, agent_with_settings, eventually, scripted_agent,
};
use super::v2::{Asked, Translator, setup};
use super::*;
use crate::Turnstile;
use crate::{OwnerId, ProviderEvent};

const MOCK_V2_AGENT: &str = include_str!("mock_acp_v2_agent.py");

/// `params` as the v2 schema's own type, which every message must fit.
fn typed<T: DeserializeOwned>(params: &Value) -> T {
    serde_json::from_value(params.clone()).expect("params that fit the v2 schema")
}

fn state(state: &str) -> Value {
    json!(["update", {"sessionUpdate": "state_update", "state": state}])
}

fn idle(stop: &str) -> Value {
    json!(["update", {"sessionUpdate": "state_update", "state": "idle", "stopReason": stop}])
}

fn says(message: &str, body: &str) -> Value {
    json!(["update", {"sessionUpdate": "agent_message_chunk", "messageId": message,
        "content": {"type": "text", "text": body}}])
}

/// The chat's finished turns, once there are `count` and none is running.
pub(super) async fn turns(agent: &CustomAgent, count: usize) -> Vec<Value> {
    let done = || {
        let state = agent.dispatcher.chat_state(&agent.chat)?;
        (state.active_turn.is_none() && state.turns.len() >= count).then_some(state.turns)
    };
    eventually(|| done().is_some()).await;
    done()
        .unwrap()
        .iter()
        .map(|turn| serde_json::to_value(turn).unwrap())
        .collect()
}

pub(super) async fn ask(agent: &mut CustomAgent, turn: &str) {
    let chat = agent.chat.clone();
    let started = json!({
        "type": "chat/turnStarted",
        "turnId": turn,
        "startedAt": "2026-12-22T00:00:00Z",
        "message": {"text": "have a look", "origin": {"kind": "user"}},
    });
    assert_eq!(agent.dispatch(&chat, started).await, None);
}

/// The call the active turn asks the client about, and its turn.
async fn asked(agent: &CustomAgent) -> (String, Value) {
    let found = || {
        let turn = agent.dispatcher.chat_state(&agent.chat)?.active_turn?;
        let turn = serde_json::to_value(turn).ok()?;
        let call = turn["responseParts"].as_array()?.iter().find_map(|part| {
            let call = &part["toolCall"];
            (call["status"] == "pending-confirmation").then(|| call.clone())
        })?;
        Some((turn["id"].as_str()?.to_owned(), call))
    };
    eventually(|| found().is_some()).await;
    found().unwrap()
}

#[tokio::test]
async fn a_v2_agent_answers_an_ahp_client() {
    let mut agent = CustomAgent::start_as(
        MOCK_V2_AGENT,
        json!({"prompt": [
            state("running"),
            ["update", {"sessionUpdate": "user_message", "messageId": "u1",
                "content": [{"type": "text", "text": "have a look"}]}],
            ["answer", "u1"],
            says("m1", "Let me "),
            ["update", {"sessionUpdate": "tool_call_update", "toolCallId": "c1", "title": "List files",
                "kind": "read", "status": "in_progress"}],
            ["update", {"sessionUpdate": "tool_call_content_chunk", "toolCallId": "c1",
                "content": {"type": "content", "content": {"type": "text", "text": "a.txt\n"}}}],
            ["update", {"sessionUpdate": "tool_call_content_chunk", "toolCallId": "c1",
                "content": {"type": "content", "content": {"type": "text", "text": "b.txt"}}}],
            ["update", {"sessionUpdate": "tool_call_update", "toolCallId": "c1", "status": "completed"}],
            says("m1", "look."),
            ["update", {"sessionUpdate": "agent_message", "messageId": "m2",
                "content": [{"type": "text", "text": "All done."}]}],
            ["update", {"sessionUpdate": "state_update", "state": "idle", "stopReason": "end_turn",
                "usage": {"inputTokens": 7, "outputTokens": 3, "totalTokens": 10}}],
        ]}),
        true,
    )
    .await;
    ask(&mut agent, "t1").await;
    let turn = turns(&agent, 1).await.remove(0);
    assert_eq!(turn["id"], "t1");
    assert_eq!(turn["state"], "complete");
    let parts = turn["responseParts"].as_array().unwrap();
    assert_eq!(parts.len(), 3, "{parts:?}");
    assert_eq!(parts[0]["content"], "Let me look.");
    assert_eq!(parts[1]["toolCall"]["status"], "completed");
    assert_eq!(
        parts[1]["toolCall"]["content"],
        json!([{"type": "text", "text": "a.txt\nb.txt"}])
    );
    assert_eq!(parts[2]["content"], "All done.");
    assert_eq!(turn["usage"]["inputTokens"], 7);

    let hello = agent.sent("initialize");
    assert_eq!(hello.len(), 1);
    assert_eq!(hello[0]["protocolVersion"], 2);
    let hello: acp::InitializeRequest = typed(&hello[0]);
    assert_eq!(hello.info.name, "labby-agent-host");
    let _new: acp::NewSessionRequest = typed(&agent.sent("session/new")[0]);
    let _prompt: acp::PromptRequest = typed(&agent.sent("session/prompt")[0]);
    agent.runtime.shutdown().await;
}

/// The work of a prompt can end before its answer comes.
#[tokio::test]
async fn a_prompt_whose_work_ended_before_its_answer_ends_its_turn() {
    let mut agent = CustomAgent::start_as(
        MOCK_V2_AGENT,
        json!({"prompt": [
            state("running"),
            ["update", {"sessionUpdate": "user_message", "messageId": "u1",
                "content": [{"type": "text", "text": "have a look"}]}],
            says("m1", "Quick."),
            idle("end_turn"),
            ["answer", "u1"],
        ]}),
        true,
    )
    .await;
    ask(&mut agent, "t1").await;
    let turn = turns(&agent, 1).await.remove(0);
    assert_eq!(turn["state"], "complete");
    assert_eq!(turn["responseParts"][0]["content"], "Quick.");
    agent.runtime.shutdown().await;
}

#[tokio::test]
async fn a_failed_v2_turn_says_why() {
    let mut agent = CustomAgent::start_as(
        MOCK_V2_AGENT,
        json!({"prompt": [
            ["answer", "u1"],
            state("running"),
            ["update", {"sessionUpdate": "state_update", "state": "idle", "stopReason": "error",
                "error": {"code": -32603, "message": "The model is overloaded"}}],
        ]}),
        true,
    )
    .await;
    ask(&mut agent, "t1").await;
    let turn = turns(&agent, 1).await.remove(0);
    assert_eq!(turn["state"], "error");
    assert!(
        turn.to_string().contains("The model is overloaded"),
        "{turn}"
    );
    agent.runtime.shutdown().await;
}

/// What Claude's adapter says of the plan's limits, in an update or in the
/// error of a turn that was refused, reaches the account in both ACP versions.
#[tokio::test]
async fn an_agents_limits_reach_its_account() {
    let limit = |status: &str| {
        json!({"status": status, "rateLimitType": "five_hour", "utilization": 0.5,
            "resetsAt": jiff::Timestamp::now().as_second() + 3600})
    };
    let update = json!({"sessionUpdate": "usage_update", "used": 1, "size": 100,
        "_meta": {"_claude/rateLimit": limit("allowed")}});
    let error = json!({"code": -32003, "message": "Quota exceeded",
        "data": {"errorKind": "rate_limit", "rateLimit": limit("rejected")}});
    for (script, profile, v2, reached) in [
        (
            MOCK_AGENT,
            json!({"on": {"session/prompt": {"updates": [update], "result": {"stopReason": "end_turn"}}}}),
            false,
            false,
        ),
        (
            MOCK_AGENT,
            json!({"on": {"session/prompt": {"error": error}}}),
            false,
            true,
        ),
        (
            MOCK_V2_AGENT,
            json!({"prompt": [["answer", "u1"], state("running"), ["update", update], idle("end_turn")]}),
            true,
            false,
        ),
        (
            MOCK_V2_AGENT,
            json!({"prompt": [["answer", "u1"], state("running"),
                ["update", {"sessionUpdate": "state_update", "state": "idle", "stopReason": "error",
                    "error": error}]]}),
            true,
            true,
        ),
    ] {
        let mut agent = CustomAgent::start_as(script, profile, v2).await;
        ask(&mut agent, "t1").await;
        turns(&agent, 1).await;
        let windows = || agent.accounts.reported(&AccountId::new("helper:own-login"));
        eventually(|| !windows().is_empty()).await;
        assert_eq!(windows()[0].used_percent, Some(50.0), "v2: {v2}");
        assert_eq!(windows()[0].limit_reached, reached, "v2: {v2}");
        agent.runtime.shutdown().await;
    }
}

/// The turn ends on the agent's word, not after the 15 quiet seconds a v1
/// agent's takes: this test gives it 5.
#[tokio::test]
async fn work_a_v2_agent_starts_by_itself_ends_when_it_says_so() {
    let agent = CustomAgent::start_as(
        MOCK_V2_AGENT,
        json!({"started": [state("running"), says("m1", "The build finished."), idle("end_turn")]}),
        true,
    )
    .await;
    let turn = turns(&agent, 1).await.remove(0);
    assert_eq!(turn["state"], "complete");
    assert_eq!(turn["message"]["origin"]["kind"], "agent");
    assert_eq!(turn["responseParts"][0]["content"], "The build finished.");
    agent.runtime.shutdown().await;
}

#[tokio::test]
async fn cancelling_a_v2_prompt_settles_it_for_the_next_one() {
    let mut agent = CustomAgent::start_as(
        MOCK_V2_AGENT,
        json!({"prompt": [
            ["answer", "u1"],
            state("running"),
            says("m1", "Working"),
            ["wait_for", "session/cancel"],
            idle("cancelled"),
        ]}),
        true,
    )
    .await;
    ask(&mut agent, "t1").await;
    let chat = agent.chat.clone();
    let dispatcher = agent.dispatcher.clone();
    eventually(|| {
        dispatcher
            .chat_state(&chat)
            .and_then(|state| state.active_turn)
            .is_some_and(|turn| !turn.response_parts.is_empty())
    })
    .await;
    let cancel = json!({"type": "chat/turnCancelled", "turnId": "t1", "duration": 1});
    assert_eq!(agent.dispatch(&chat, cancel).await, None);
    ask(&mut agent, "t2").await;
    let turns = turns(&agent, 2).await;
    assert_eq!(turns[0]["state"], "cancelled");
    assert_eq!(turns[1]["id"], "t2");
    assert_eq!(turns[1]["state"], "cancelled");
    let _cancel: acp::CancelSessionNotification = typed(&agent.sent("session/cancel")[0]);
    agent.runtime.shutdown().await;
}

#[tokio::test]
async fn v2_settings_are_offered_and_set() {
    let mut agent = CustomAgent::start_as(
        MOCK_V2_AGENT,
        json!({"setup": {
            "configOptions": [
                {"configId": "mode", "name": "Mode", "type": "select", "currentValue": "ask",
                    "options": [{"value": "ask", "name": "Ask"}, {"value": "code", "name": "Code"}]},
                {"configId": "fast", "name": "Fast", "type": "boolean", "currentValue": false},
                {"configId": "later", "name": "Later", "type": "_slider", "currentValue": 3},
            ],
            "availableCommands": [{"name": "review", "description": "Review the diff"}],
        }}),
        true,
    )
    .await;
    assert_eq!(agent.setting("mode"), Some(json!("ask")));
    assert_eq!(agent.setting("later"), None);
    assert_eq!(agent.set(json!({"mode": "code"})).await, None);
    eventually(|| agent.sent("session/set_config_option").len() == 1).await;
    assert_eq!(agent.set(json!({"fast": true})).await, None);
    eventually(|| agent.sent("session/set_config_option").len() == 2).await;
    let sent = agent.sent("session/set_config_option");
    assert_eq!(
        sent,
        [
            json!({"sessionId": "s-1", "configId": "mode", "type": "id", "value": "code"}),
            json!({"sessionId": "s-1", "configId": "fast", "type": "boolean", "value": true}),
        ]
    );
    for params in &sent {
        let _set: acp::SetSessionConfigOptionRequest = typed(params);
    }
    assert_eq!(agent.sent("session/set_mode"), Vec::<Value>::new());
    assert_eq!(agent.setting("mode"), Some(json!("code")));
    agent.runtime.shutdown().await;
}

#[tokio::test]
async fn a_v2_command_permission_is_asked_and_answered() {
    let mut agent = CustomAgent::start_as(
        MOCK_V2_AGENT,
        json!({"prompt": [
            ["answer", "u1"],
            state("running"),
            ["ask", "p1", "session/request_permission", {
                "title": "Run the tests?",
                "description": "It takes a minute.",
                "subject": {"type": "command", "command": "make test", "cwd": "/tmp"},
                "options": [
                    {"optionId": "yes", "name": "Allow", "kind": "allow_once"},
                    {"optionId": "no", "name": "Deny", "kind": "reject_once"},
                ],
            }],
            state("requires_action"),
            ["wait", "p1"],
            state("running"),
            says("m1", "They pass."),
            idle("end_turn"),
        ]}),
        true,
    )
    .await;
    ask(&mut agent, "t1").await;
    let (turn, call) = asked(&agent).await;
    assert_eq!(call["confirmationTitle"], "Run the tests?");
    assert_eq!(call["invocationMessage"], "make test\n\nIt takes a minute.");
    assert_eq!(call["toolInput"], r#"{"command":"make test","cwd":"/tmp"}"#);
    let confirmed = json!({
        "type": "chat/toolCallConfirmed", "turnId": turn, "toolCallId": call["toolCallId"],
        "approved": true, "confirmed": "user-action", "selectedOptionId": "yes",
    });
    let chat = agent.chat.clone();
    assert_eq!(agent.dispatch(&chat, confirmed).await, None);
    let turn = turns(&agent, 1).await.remove(0);
    assert_eq!(turn["state"], "complete");
    // No update of the agent's names the call, so the answer ends it.
    assert_eq!(turn["responseParts"][0]["toolCall"]["status"], "completed");
    assert_eq!(turn["responseParts"][1]["content"], "They pass.");
    agent.runtime.shutdown().await;
}

/// Someone answered in the agent's own app, so the client's question goes and
/// the call it was about runs on.
#[tokio::test]
async fn a_permission_the_agent_withdraws_no_longer_waits() {
    let mut agent = CustomAgent::start_as(
        MOCK_V2_AGENT,
        json!({"prompt": [
            ["answer", "u1"],
            state("running"),
            ["update", {"sessionUpdate": "tool_call_update", "toolCallId": "c1", "title": "Edit",
                "status": "pending"}],
            ["ask", "p1", "session/request_permission", {
                "title": "Allow the edit?",
                "subject": {"type": "tool_call", "toolCall": {"toolCallId": "c1"}},
                "options": [{"optionId": "yes", "name": "Allow", "kind": "allow_once"}],
            }],
            ["ask", "q1", "elicitation/create", {"mode": "form", "message": "Which branch?",
                "requestedSchema": {"type": "object", "properties": {"branch": {"type": "string"}}}}],
            ["notify", "$/cancel_request", {"requestId": "p1"}],
            ["notify", "$/cancel_request", {"requestId": "q1"}],
            ["wait", "p1"],
            ["wait", "q1"],
            ["wait_for", "session/cancel"],
            idle("cancelled"),
        ]}),
        true,
    )
    .await;
    ask(&mut agent, "t1").await;
    let parts = || {
        let turn = agent.dispatcher.chat_state(&agent.chat)?.active_turn?;
        serde_json::to_value(turn.response_parts).ok()
    };
    eventually(|| parts().is_some_and(|parts| parts[0]["toolCall"]["status"] == "running")).await;
    eventually(|| parts().is_some_and(|parts| parts[1]["response"] == "cancel")).await;
    assert_eq!(parts().unwrap()[0]["toolCall"]["confirmed"], "not-needed");
    agent.runtime.shutdown().await;
}

/// The versions the agent was offered, in order.
fn offered(agent: &CustomAgent) -> Vec<Value> {
    agent
        .sent("initialize")
        .iter()
        .map(|params| params["protocolVersion"].clone())
        .collect()
}

/// Both ways an agent without v2 answers the offer: with an error, and by
/// choosing version 1.
#[tokio::test]
async fn a_v1_agent_is_served_as_before_when_v2_is_on() {
    for refuses in [true, false] {
        let mut profile = agent_with_settings();
        profile["only_v1"] = json!(refuses);
        let mut agent = CustomAgent::start_as(MOCK_AGENT, profile, true).await;
        assert_eq!(offered(&agent), [2, 1], "refuses: {refuses}");
        ask(&mut agent, "t1").await;
        let turn = turns(&agent, 1).await.remove(0);
        assert_eq!(turn["state"], "complete");
        assert_eq!(turn["responseParts"][1]["content"], "All done.");
        assert_eq!(agent.set(json!({"mode": "code"})).await, None);
        eventually(|| !agent.sent("session/set_mode").is_empty()).await;
        assert_eq!(agent.sent("session/new").len(), 1);
        assert!(
            agent.sent("session/new")[0].get("replayFrom").is_none(),
            "no v2 field reaches it"
        );
        // Started again, it is not offered v2 again.
        agent
            .call("disposeSession", json!({"channel": CustomAgent::SESSION}))
            .await;
        eventually(|| lock(&agent.runtime.processes).is_empty()).await;
        agent.runtime.start(start("h2", None)).await.unwrap();
        assert_eq!(offered(&agent), [2, 1, 1]);
        agent.runtime.shutdown().await;
    }
}

#[tokio::test]
async fn v2_is_not_offered_unless_it_is_turned_on() {
    assert!(!ProviderConfig::default().acp_v2);
    let mut agent = CustomAgent::start(agent_with_settings()).await;
    ask(&mut agent, "t1").await;
    turns(&agent, 1).await;
    assert_eq!(offered(&agent), [1]);
    let hello = &agent.sent("initialize")[0];
    assert!(hello.get("info").is_none() && hello.get("capabilities").is_none());
    agent.runtime.shutdown().await;
}

fn start(session: &str, resume: Option<&str>) -> StartSession {
    StartSession {
        session_id: SessionId::new(session),
        owner: OwnerId::new("jake"),
        provider: ProviderKind::from_name("helper").unwrap(),
        account: AccountLaunch {
            account_id: AccountId::new("a1"),
            env: BTreeMap::new(),
        },
        cwd: PathBuf::from("/tmp"),
        additional_directories: Vec::new(),
        mcp_servers: Vec::new(),
        resume: resume.map(str::to_owned),
        fork: None,
        extras: crate::SessionExtras::default(),
    }
}

/// A resume asks for the history from its start, which ends before the state
/// the session is in now.
#[tokio::test]
async fn a_v2_session_resumes_with_its_history() {
    let dir = tempfile::tempdir().unwrap();
    let profile = json!({
        "setup": {"availableCommands": [{"name": "review", "description": "Review"}]},
        "resumed": [
            ["update", {"sessionUpdate": "user_message", "messageId": "u1",
                "content": [{"type": "text", "text": "hi"}]}],
            ["update", {"sessionUpdate": "agent_message", "messageId": "m1",
                "content": [{"type": "text", "text": "hello"}]}],
            ["update", {"sessionUpdate": "replay_complete"}],
            state("running"),
        ],
    });
    let (spec, transcript) = scripted_agent(dir.path(), MOCK_V2_AGENT, &profile);
    let config = ProviderConfig {
        custom: BTreeMap::from([("helper".to_owned(), spec)]),
        shutdown_grace: Duration::from_millis(500),
        acp_v2: true,
        ..ProviderConfig::default()
    };
    let (sink, mut events) = mpsc::channel(64);
    let runtime = AcpProviderRuntime::new(config, sink);
    let started = runtime.start(start("h1", Some("old"))).await.unwrap();
    assert_eq!(started.result, json!({}));
    let mut seen = Vec::new();
    while let Ok(ProviderEvent::Notification { method, params, .. }) = events.try_recv() {
        let kind = params["update"]["sessionUpdate"]
            .as_str()
            .unwrap_or(&method);
        seen.push(kind.to_owned());
    }
    assert_eq!(
        seen,
        [
            "_labby/history_started",
            "user_message_chunk",
            "agent_message_chunk",
            "_labby/history_loaded",
            "_labby/agent_state",
            "_labby/history_loaded",
            "available_commands_update",
        ]
    );
    let lines = std::fs::read_to_string(&transcript).unwrap();
    let resume = lines
        .lines()
        .map(|line| serde_json::from_str::<String>(line).unwrap())
        .map(|line| serde_json::from_str::<Value>(&line).unwrap())
        .find(|message| message["method"] == "session/resume")
        .unwrap();
    assert_eq!(
        resume["params"],
        json!({"sessionId": "old", "cwd": "/tmp", "mcpServers": [], "replayFrom": {"type": "start"}})
    );
    let _resume: acp::ResumeSessionRequest = typed(&resume["params"]);
    runtime.shutdown().await;
}

/// What the mapper gets for one update of session `s`.
fn told(v2: &mut Translator, update: Value) -> Vec<Value> {
    v2.update(json!({"sessionId": "s", "update": update}))
        .into_iter()
        .map(|(method, params)| match params.get("update") {
            Some(update) => update.clone(),
            None => json!({"method": method, "params": params}),
        })
        .collect()
}

fn agent_state(v2: &mut Translator, state: &str) -> Vec<Value> {
    told(v2, json!({"sessionUpdate": "state_update", "state": state}))
}

fn prompt(v2: &mut Translator) {
    let (_, _, asked) = v2
        .request("session/prompt", json!({"sessionId": "s"}), false)
        .unwrap();
    assert_eq!(asked, Asked::Prompt("s".to_owned()));
}

type Answer = oneshot::Receiver<(std::result::Result<Value, Value>, Turnstile)>;

fn taken(v2: &mut Translator, message: &str) -> Answer {
    let (reply, answer) = oneshot::channel();
    v2.prompt_taken("s", &json!({"messageId": message}), reply);
    answer
}

#[test]
fn a_repeated_or_first_idle_completes_nothing() {
    let mut v2 = Translator::default();
    prompt(&mut v2);
    let mut answer = taken(&mut v2, "u1");
    assert_eq!(agent_state(&mut v2, "idle"), Vec::<Value>::new());
    assert!(answer.try_recv().is_err(), "its work has yet to start");
    assert_eq!(agent_state(&mut v2, "running").len(), 1);
    assert_eq!(agent_state(&mut v2, "requires_action"), Vec::<Value>::new());
    assert_eq!(agent_state(&mut v2, "running"), Vec::<Value>::new());
    // Losing sight of the work does not end it.
    assert_eq!(agent_state(&mut v2, "unknown").len(), 1);
    assert!(answer.try_recv().is_err());
    assert_eq!(agent_state(&mut v2, "idle").len(), 1);
    assert_eq!(
        answer.try_recv().unwrap().0,
        Ok(json!({"stopReason": "end_turn"}))
    );
    assert_eq!(agent_state(&mut v2, "idle"), Vec::<Value>::new());
}

/// Work the agent started by itself ends while the prompt sent during it has
/// not been answered: that end is not the prompt's.
#[test]
fn a_prompt_waits_for_its_own_work() {
    let mut v2 = Translator::default();
    agent_state(&mut v2, "running");
    prompt(&mut v2);
    agent_state(&mut v2, "idle");
    let message = json!({"sessionUpdate": "user_message", "messageId": "u2",
        "content": [{"type": "text", "text": "hi"}]});
    told(&mut v2, message);
    let mut answer = taken(&mut v2, "u2");
    assert!(answer.try_recv().is_err());
    agent_state(&mut v2, "running");
    agent_state(&mut v2, "idle");
    assert!(answer.try_recv().is_ok());
}

#[test]
fn a_cancel_settles_a_prompt_that_started_nothing() {
    let mut v2 = Translator::default();
    let cancelled = Ok(json!({"stopReason": "cancelled"}));
    prompt(&mut v2);
    let mut before = taken(&mut v2, "u1");
    v2.cancel("s");
    assert_eq!(before.try_recv().unwrap().0, cancelled);
    // The answer can also cross the cancel.
    prompt(&mut v2);
    v2.cancel("s");
    assert_eq!(taken(&mut v2, "u2").try_recv().unwrap().0, cancelled);
    // A closed session leaves no caller waiting.
    prompt(&mut v2);
    let mut open = taken(&mut v2, "u3");
    v2.retain(|_| false);
    assert_eq!(open.try_recv().unwrap().0, cancelled);
}

#[test]
fn a_terminal_shows_in_the_call_that_has_it() {
    let mut v2 = Translator::default();
    let call = json!({"sessionUpdate": "tool_call_update", "toolCallId": "c1", "title": "Build",
        "status": "in_progress", "content": [{"type": "terminal", "terminalId": "t1"}]});
    assert_eq!(told(&mut v2, call)[0]["content"], json!([]));
    // "é" is split between the two chunks: "caf\xc3" and "\xa9".
    told(
        &mut v2,
        json!({"sessionUpdate": "terminal_output_chunk", "terminalId": "t1", "data": "Y2Fmww=="}),
    );
    let more = told(
        &mut v2,
        json!({"sessionUpdate": "terminal_output_chunk", "terminalId": "t1", "data": "qQ=="}),
    );
    assert_eq!(
        more,
        [
            json!({"sessionUpdate": "tool_call_update", "toolCallId": "c1",
            "content": [{"type": "content", "content": {"type": "text", "text": "café"}}]})
        ]
    );
    let exited = json!({"sessionUpdate": "terminal_update", "terminalId": "t1",
        "exitStatus": {"exitCode": 2}});
    assert_eq!(
        told(&mut v2, exited)[0]["content"][0]["content"]["text"],
        "café\n[exit code 2]"
    );
    // One no call has goes on as sent.
    let other =
        json!({"sessionUpdate": "terminal_output_chunk", "terminalId": "t2", "data": "aGk="});
    assert_eq!(told(&mut v2, other.clone()), [other]);
}

#[test]
fn a_tool_call_patch_clears_and_ends_as_v1_has_it() {
    let mut v2 = Translator::default();
    let mut patch = |fields: Value| {
        let mut update = json!({"sessionUpdate": "tool_call_update", "toolCallId": "c1"});
        update
            .as_object_mut()
            .unwrap()
            .extend(fields.as_object().unwrap().clone());
        told(&mut v2, update).remove(0)
    };
    let text = |body: &str| json!({"type": "content", "content": {"type": "text", "text": body}});
    let shown = patch(json!({"title": null, "status": "paused", "content": [text("one")]}));
    assert_eq!(
        shown,
        json!({"sessionUpdate": "tool_call_update", "toolCallId": "c1", "status": "in_progress",
            "content": [text("one")]})
    );
    assert_eq!(patch(json!({"content": null}))["content"], json!([]));
    let ended = patch(json!({"status": "cancelled"}));
    assert_eq!(ended["status"], "failed");
    assert_eq!(ended["content"], json!([text("The tool was cancelled")]));
}

#[test]
fn a_diff_shows_its_patch_or_what_changed() {
    let shown = |diff: Value| {
        let call =
            json!({"sessionUpdate": "tool_call_update", "toolCallId": "c1", "content": [diff]});
        told(&mut Translator::default(), call).remove(0)["content"][0].clone()
    };
    let patch = |body: &str| json!({"format": "git_patch", "text": body});
    assert_eq!(
        shown(
            json!({"type": "diff", "changes": [{"operation": "add", "path": "/w/a"}],
            "patch": patch("--- /dev/null\n+++ b/a\n@@ -0,0 +1,2 @@\n+one\n+two\n")})
        ),
        json!({"type": "diff", "path": "/w/a", "newText": "one\ntwo\n"})
    );
    // The file's own line endings stay.
    assert_eq!(
        shown(
            json!({"type": "diff", "changes": [{"operation": "add", "path": "/w/a"}],
            "patch": patch("--- /dev/null\n+++ b/a\n@@ -0,0 +1,2 @@\n+one\r\n+two\r\n\\ No newline at end of file\n")})
        )["newText"],
        "one\r\ntwo\r"
    );
    let edit = "--- a/a\n+++ b/a\n@@ -1 +1 @@\n-one\n+two\n";
    assert_eq!(
        shown(
            json!({"type": "diff", "changes": [{"operation": "modify", "path": "/w/a"}],
            "patch": patch(edit)})
        )["content"]["text"],
        edit
    );
    assert_eq!(
        shown(json!({"type": "diff", "changes": [
            {"operation": "modify", "path": "/w/a"},
            {"operation": "move", "oldPath": "/w/b", "path": "/w/c"},
        ]}))["content"]["text"],
        "Modified /w/a\nMoved /w/b to /w/c"
    );
}

#[test]
fn patches_of_usage_go_on_whole() {
    let mut v2 = Translator::default();
    told(
        &mut v2,
        json!({"sessionUpdate": "usage_update", "used": 10, "size": 100}),
    );
    assert_eq!(
        told(
            &mut v2,
            json!({"sessionUpdate": "usage_update", "used": 20})
        ),
        [json!({"sessionUpdate": "usage_update", "used": 20, "size": 100})]
    );
}

#[test]
fn opening_a_v2_session_names_its_transports() {
    let mut v2 = Translator::default();
    let open = |server: Value| {
        json!({"cwd": "/tmp", "mcpServers": [server],
        "systemPrompt": {"content": [{"type": "text", "text": "Be brief."}]}})
    };
    let stdio = json!({"name": "files", "command": "/bin/files", "args": [], "env": []});
    let refused = v2.request("session/new", open(stdio.clone()), false);
    assert!(matches!(refused, Err(AgentHostError::InvalidRequest(_))));
    let (method, params, _) = v2.request("session/new", open(stdio), true).unwrap();
    assert_eq!(method, "session/new");
    assert_eq!(params["mcpServers"][0]["type"], "stdio");
    assert_eq!(params["systemPrompt"]["mode"], "append");
    let _new: acp::NewSessionRequest = typed(&params);
}

#[test]
fn a_setup_answer_without_commands_adds_no_update() {
    let mut answer = json!({"sessionId": "s", "configOptions": [
        {"configId": "model", "name": "Model", "type": "select", "currentValue": "a", "options": []},
    ]});
    assert_eq!(setup(None, &mut answer), None);
    assert_eq!(answer["configOptions"][0]["id"], "model");
    assert!(answer["configOptions"][0].get("configId").is_none());
}

/// A runtime that offers v2 to one agent named `helper`, and what reads the
/// versions that agent was offered.
fn offering(
    dir: &std::path::Path,
    profile: &Value,
) -> (
    AcpProviderRuntime,
    impl Fn() -> Vec<i64> + use<>,
    mpsc::Receiver<ProviderEvent>,
) {
    let (spec, transcript) = scripted_agent(dir, MOCK_AGENT, profile);
    let config = ProviderConfig {
        custom: BTreeMap::from([("helper".to_owned(), spec)]),
        initialize_timeout: Duration::from_secs(3),
        shutdown_grace: Duration::from_millis(500),
        acp_v2: true,
        ..ProviderConfig::default()
    };
    let versions = move || {
        let lines = std::fs::read_to_string(&transcript).unwrap_or_default();
        lines
            .lines()
            .map(|line| serde_json::from_str::<String>(line).unwrap())
            .map(|line| serde_json::from_str::<Value>(&line).unwrap())
            .filter(|message| message["method"] == "initialize")
            .filter_map(|message| message["params"]["protocolVersion"].as_i64())
            .collect()
    };
    let (sink, events) = mpsc::channel(64);
    (AcpProviderRuntime::new(config, sink), versions, events)
}

/// An agent that breaks on the offer instead of refusing it still has v1. It
/// said nothing about v2, so it is offered again.
#[tokio::test]
async fn an_agent_that_breaks_on_the_v2_offer_is_served_with_v1() {
    for breaks in ["exit", "silent"] {
        let dir = tempfile::tempdir().unwrap();
        let (runtime, versions, _events) = offering(dir.path(), &json!({"only_v1": breaks}));
        runtime.start(start("h1", None)).await.unwrap();
        assert_eq!(versions(), [2, 1], "{breaks}");
        runtime.close(&SessionId::new("h1")).await.unwrap();
        runtime.start(start("h2", None)).await.unwrap();
        assert_eq!(versions(), [2, 1, 2, 1], "{breaks}");
        runtime.shutdown().await;
    }
}

#[tokio::test]
async fn a_version_nobody_offered_fails_and_says_so() {
    let dir = tempfile::tempdir().unwrap();
    let (runtime, versions, _events) =
        offering(dir.path(), &json!({"initialize": {"protocolVersion": 3}}));
    let error = runtime.start(start("h1", None)).await.unwrap_err();
    assert!(error.to_string().contains("version 3"), "{error}");
    assert_eq!(versions(), [2]);
}

/// An agent updated under a running Labby gets the offer again, also when it
/// has dropped version 1.
#[tokio::test]
async fn an_updated_agent_is_offered_v2_again() {
    let updated = MOCK_AGENT.replace(
        r#""agentCapabilities": {}}"#,
        r#""agentCapabilities": {}, "agentInfo": {"name": "mock", "version": "2"}}"#,
    );
    assert_ne!(updated, MOCK_AGENT);
    let dir = tempfile::tempdir().unwrap();
    let (runtime, versions, _events) = offering(dir.path(), &json!({}));
    let script = dir.path().join("mock_acp_agent.py");
    let restart = async |session: &str| {
        let started = runtime.start(start(session, None)).await;
        if started.is_ok() {
            runtime.close(&SessionId::new(session)).await.unwrap();
        }
        started.is_ok()
    };
    assert!(restart("h1").await);
    assert!(restart("h2").await);
    assert_eq!(versions(), [2, 1, 1]);
    std::fs::write(&script, updated).unwrap();
    assert!(restart("h3").await);
    assert!(restart("h4").await);
    assert_eq!(versions(), [2, 1, 1, 1, 2, 1]);
    std::fs::write(&script, MOCK_V2_AGENT).unwrap();
    assert!(!restart("h5").await, "it no longer speaks version 1");
    assert!(restart("h6").await);
    assert_eq!(versions(), [2, 1, 1, 1, 2, 1, 1, 2]);
    runtime.shutdown().await;
}

/// v1 has no title or description on the request itself, so they stay as
/// they were: without effect.
#[tokio::test]
async fn a_v1_permission_ignores_the_fields_v2_added() {
    let mut agent = CustomAgent::start(json!({"prompt_requests": [{
        "method": "session/request_permission",
        "params": {
            "title": "From v2", "description": "Also from v2",
            "toolCall": {"toolCallId": "c1", "title": "Write a file"},
            "options": [{"optionId": "yes", "name": "Allow", "kind": "allow_once"}],
        },
    }]}))
    .await;
    ask(&mut agent, "t1").await;
    let (_, call) = asked(&agent).await;
    assert_eq!(call["confirmationTitle"], "Write a file");
    assert_eq!(call["invocationMessage"], "Write a file");
    agent.runtime.shutdown().await;
}

/// A question about no tool call has only its own call to close.
#[tokio::test]
async fn a_withdrawn_question_with_no_call_of_its_own_ends() {
    let mut agent = CustomAgent::start_as(
        MOCK_V2_AGENT,
        json!({"prompt": [
            ["answer", "u1"],
            state("running"),
            ["ask", "p1", "session/request_permission", {
                "title": "Go on?",
                "options": [{"optionId": "yes", "name": "Allow", "kind": "allow_once"}],
            }],
            ["notify", "$/cancel_request", {"requestId": "p1"}],
            ["wait", "p1"],
            says("m1", "Going on."),
            idle("end_turn"),
        ]}),
        true,
    )
    .await;
    ask(&mut agent, "t1").await;
    let turn = turns(&agent, 1).await.remove(0);
    assert_eq!(turn["state"], "complete");
    let parts = &turn["responseParts"];
    assert_eq!(parts[0]["toolCall"]["displayName"], "Go on?");
    assert_eq!(parts[0]["toolCall"]["status"], "completed");
    assert_eq!(parts[0]["toolCall"]["success"], false);
    assert_eq!(parts[1]["content"], "Going on.");
    agent.runtime.shutdown().await;
}

fn agent_stops(v2: &mut Translator, reason: &str) -> Vec<Value> {
    told(
        v2,
        json!({"sessionUpdate": "state_update", "state": "idle", "stopReason": reason}),
    )
}

/// ACP v2 lets an agent take a prompt before it reports the end of the work
/// cancelled ahead of it. That end is not the new prompt's.
#[test]
fn a_prompt_sent_after_a_cancel_outlives_the_cancelled_work() {
    let done = Ok(json!({"stopReason": "end_turn"}));
    // The new prompt is answered before the cancelled work ends, or after.
    for early in [true, false] {
        let mut v2 = Translator::default();
        agent_state(&mut v2, "running");
        v2.cancel("s");
        prompt(&mut v2);
        told(
            &mut v2,
            json!({"sessionUpdate": "user_message", "messageId": "u2",
                "content": [{"type": "text", "text": "hi"}]}),
        );
        let first = early.then(|| taken(&mut v2, "u2"));
        agent_stops(&mut v2, "cancelled");
        let mut answer = first.unwrap_or_else(|| taken(&mut v2, "u2"));
        assert!(answer.try_recv().is_err(), "early: {early}");
        agent_state(&mut v2, "running");
        agent_stops(&mut v2, "end_turn");
        assert_eq!(answer.try_recv().unwrap().0, done, "early: {early}");
    }
}

/// A cancel can cross the first `running` of the prompt it stops, which the
/// host has settled by then.
#[test]
fn a_cancelled_prompt_that_started_late_does_not_end_the_next() {
    let mut v2 = Translator::default();
    prompt(&mut v2);
    let mut first = taken(&mut v2, "u1");
    v2.cancel("s");
    assert!(first.try_recv().is_ok());
    prompt(&mut v2);
    let mut second = taken(&mut v2, "u2");
    agent_state(&mut v2, "running");
    agent_stops(&mut v2, "cancelled");
    assert!(second.try_recv().is_err());
    agent_state(&mut v2, "running");
    agent_stops(&mut v2, "end_turn");
    assert!(second.try_recv().is_ok());
}

/// Work that went on already when the prompt was sent, and ended with no word
/// of the prompt, was not the prompt's. The echo may follow the answer.
#[test]
fn work_that_was_going_on_does_not_answer_a_prompt() {
    let mut v2 = Translator::default();
    agent_state(&mut v2, "running");
    prompt(&mut v2);
    agent_stops(&mut v2, "end_turn");
    let mut answer = taken(&mut v2, "u1");
    assert!(answer.try_recv().is_err());
    agent_state(&mut v2, "running");
    agent_stops(&mut v2, "end_turn");
    assert!(answer.try_recv().is_ok());
    // Work that began after the prompt was sent is its own.
    prompt(&mut v2);
    agent_state(&mut v2, "running");
    agent_stops(&mut v2, "end_turn");
    assert!(taken(&mut v2, "u2").try_recv().is_ok());
}

/// An agent that never knew that the work had begun can still say it is over.
#[test]
fn an_idle_after_unknown_ends_a_prompt() {
    let mut v2 = Translator::default();
    prompt(&mut v2);
    let mut answer = taken(&mut v2, "u1");
    agent_state(&mut v2, "unknown");
    assert!(answer.try_recv().is_err());
    agent_state(&mut v2, "idle");
    assert!(answer.try_recv().is_ok());
}

/// Output past what clients are shown sends them nothing more, and how the
/// command ended still fits.
#[test]
fn output_past_the_limit_is_not_sent_again_and_again() {
    let mut v2 = Translator::default();
    let call = json!({"sessionUpdate": "tool_call_update", "toolCallId": "c1",
        "status": "in_progress", "content": [{"type": "terminal", "terminalId": "t1"}]});
    told(&mut v2, call);
    // 30,000 times "a".
    let chunk = json!({"sessionUpdate": "terminal_output_chunk", "terminalId": "t1",
        "data": "YWFh".repeat(10_000)});
    assert_eq!(told(&mut v2, chunk.clone()).len(), 1);
    assert_eq!(told(&mut v2, chunk).len(), 0);
    let exited = json!({"sessionUpdate": "terminal_update", "terminalId": "t1",
        "exitStatus": {"exitCode": 2}});
    let shown = told(&mut v2, exited).remove(0);
    let shown = shown["content"][0]["content"]["text"].as_str().unwrap();
    assert!(shown.ends_with("aaa\n[truncated]\n[exit code 2]"));
    assert!(shown.chars().count() < 20_000);

    let more = json!({"sessionUpdate": "tool_call_content_chunk", "toolCallId": "c2",
        "content": {"type": "content", "content": {"type": "text", "text": "b".repeat(30_000)}}});
    assert_eq!(told(&mut v2, more.clone()).len(), 1);
    assert_eq!(told(&mut v2, more).len(), 0);
}

/// A terminal that reports its end after its call did is not kept for good,
/// or a long session would run out of room for new ones.
#[test]
fn terminals_of_finished_calls_do_not_pile_up() {
    let mut v2 = Translator::default();
    let call = |status: &str| {
        json!({"sessionUpdate": "tool_call_update", "toolCallId": "c", "status": status,
            "content": [{"type": "terminal", "terminalId": "last"}]})
    };
    agent_state(&mut v2, "running");
    for index in 0..1024 {
        let late = json!({"sessionUpdate": "terminal_update", "terminalId": format!("t{index}"),
            "exitStatus": {"exitCode": 0}});
        told(&mut v2, late);
    }
    agent_state(&mut v2, "idle");
    told(&mut v2, call("in_progress"));
    let output =
        json!({"sessionUpdate": "terminal_output_chunk", "terminalId": "last", "data": "aGk="});
    assert_eq!(
        told(&mut v2, output)[0]["content"][0]["content"]["text"],
        "hi"
    );
}

/// Happier keeps both texts of an edit it has no line numbers for, and so no
/// Git patch.
#[test]
fn an_edit_without_a_patch_shows_the_texts_beside_it() {
    let shown = |operation: &str, old: Value| {
        let diff = json!({"type": "diff", "changes": [{"operation": operation, "path": "/w/a"}],
            "_meta": {"happier": {"oldText": old, "newText": "two"}}});
        let call =
            json!({"sessionUpdate": "tool_call_update", "toolCallId": "c1", "content": [diff]});
        told(&mut Translator::default(), call).remove(0)["content"][0].clone()
    };
    assert_eq!(
        shown("modify", json!("one")),
        json!({"type": "diff", "path": "/w/a", "oldText": "one", "newText": "two"})
    );
    // v1 takes an edit with no old text for a new file.
    assert_eq!(
        shown("modify", Value::Null),
        json!({"type": "diff", "path": "/w/a", "oldText": "", "newText": "two"})
    );
    assert_eq!(
        shown("add", Value::Null),
        json!({"type": "diff", "path": "/w/a", "newText": "two"})
    );
}

/// v2 leaves a compaction's status out of an update that does not change it.
#[tokio::test]
async fn a_compaction_shows_once_for_each_status() {
    let compaction = |fields: Value| {
        let mut update = json!({"sessionUpdate": "compaction_update", "compactionId": "k"});
        let fields = fields.as_object().unwrap().clone();
        update.as_object_mut().unwrap().extend(fields);
        json!(["update", update])
    };
    let mut agent = CustomAgent::start_as(
        MOCK_V2_AGENT,
        json!({"prompt": [
            ["answer", "u1"],
            state("running"),
            compaction(json!({"status": "in_progress"})),
            compaction(json!({"status": "completed"})),
            compaction(json!({"summary": [{"type": "text", "text": "So far"}]})),
            idle("end_turn"),
        ]}),
        true,
    )
    .await;
    ask(&mut agent, "t1").await;
    let turn = turns(&agent, 1).await.remove(0);
    let shown: Vec<&Value> = turn["responseParts"]
        .as_array()
        .unwrap()
        .iter()
        .map(|part| &part["content"])
        .collect();
    assert_eq!(
        shown,
        ["Compacting the conversation", "Compacted the conversation"]
    );
    agent.runtime.shutdown().await;
}

/// Interop with a real ACP v2 agent: `LABBY_TEST_ACP_V2_AGENT` names a script
/// for `node` that serves one on stdio and asks one permission in its turn.
/// How to run it: docs/dev/TESTING.md, "Tests that need an operator's setup".
#[tokio::test]
#[ignore = "needs node and a real ACP v2 agent: set LABBY_TEST_ACP_V2_AGENT to its script, see docs/dev/TESTING.md"]
async fn a_real_v2_agent_completes_a_turn() {
    let script = std::env::var_os("LABBY_TEST_ACP_V2_AGENT")
        .map(PathBuf::from)
        .expect("LABBY_TEST_ACP_V2_AGENT must name the agent's script");
    assert!(
        script.is_file(),
        "LABBY_TEST_ACP_V2_AGENT is no file: {}",
        script.display()
    );
    assert!(
        process::find_command("node").is_some(),
        "node is not on the PATH"
    );
    let dir = tempfile::tempdir().unwrap();
    let mut spec = LaunchSpec::new("node");
    spec.args = vec![script.to_string_lossy().into_owned()];
    let transcript = dir.path().join("transcript.jsonl");
    let mut agent = CustomAgent::run(dir, spec, transcript, true).await;
    ask(&mut agent, "t1").await;
    let (turn, call) = asked(&agent).await;
    let confirmed = json!({
        "type": "chat/toolCallConfirmed", "turnId": turn, "toolCallId": call["toolCallId"],
        "approved": true, "confirmed": "user-action",
        "selectedOptionId": call["options"][0]["id"],
    });
    let chat = agent.chat.clone();
    assert_eq!(agent.dispatch(&chat, confirmed).await, None);
    let turn = turns(&agent, 1).await.remove(0);
    eprintln!("{turn:#}");
    assert_eq!(turn["id"], "t1");
    assert_eq!(turn["state"], "complete");
    assert_ne!(turn["responseParts"], json!([]));
    agent.runtime.shutdown().await;
}

/// The kinds of mistake an agent can make in its own requests are answered.
#[tokio::test]
async fn a_request_whose_params_are_no_object_is_refused() {
    let script = MOCK_V2_AGENT.replace(
        r#"send({"method": args[0], "params": args[1]})"#,
        r#"send({"id": 77, "method": args[0], "params": args[1]})"#,
    );
    assert_ne!(script, MOCK_V2_AGENT);
    let mut agent = CustomAgent::start_as(
        &script,
        json!({"prompt": [
            ["answer", "u1"],
            state("running"),
            ["notify", "session/request_permission", ["oops"]],
            ["wait", 77],
            says("m1", "Going on."),
            idle("end_turn"),
        ]}),
        true,
    )
    .await;
    ask(&mut agent, "t1").await;
    let turn = turns(&agent, 1).await.remove(0);
    assert_eq!(turn["state"], "complete");
    assert_eq!(turn["responseParts"][0]["content"], "Going on.");
    agent.runtime.shutdown().await;
}

/// v1 sends a call's whole content again with each chunk.
#[test]
fn a_call_with_many_large_blocks_stops_growing_and_says_so() {
    let mut v2 = Translator::default();
    let image = json!({"sessionUpdate": "tool_call_content_chunk", "toolCallId": "c1",
        "content": {"type": "content",
            "content": {"type": "image", "mimeType": "image/png", "data": "a".repeat(1 << 20)}}});
    let sent: Vec<Value> = (0..40).flat_map(|_| told(&mut v2, image.clone())).collect();
    // 1, 2 and 3 images, then the note in place of the fourth.
    assert_eq!(sent.len(), 4);
    let last = sent[3]["content"].as_array().unwrap();
    assert_eq!(last.len(), 4);
    assert_eq!(
        last[3]["content"]["text"],
        "[more content left out: too much to keep]"
    );
    // One block shows whatever its size, and the next call starts afresh.
    let large = json!({"sessionUpdate": "tool_call_update", "toolCallId": "c2",
        "content": [{"type": "content",
            "content": {"type": "image", "mimeType": "image/png", "data": "a".repeat(6 << 20)}}]});
    let shown = told(&mut v2, large).remove(0);
    assert_eq!(shown["content"][0]["content"]["type"], "image");
}

/// All the calls of a session share one limit, which a finished one gives back.
#[test]
fn a_sessions_calls_share_a_limit() {
    let mut v2 = Translator::default();
    let mut call = |id: String, status: &str| {
        let call = json!({"sessionUpdate": "tool_call_update", "toolCallId": id, "status": status,
            "content": [{"type": "content",
                "content": {"type": "image", "mimeType": "image/png", "data": "a".repeat(15 << 20)}}]});
        told(&mut v2, call).remove(0)["content"][0]["content"]["type"].clone()
    };
    for index in 0..4 {
        assert_eq!(call(format!("c{index}"), "in_progress"), "image");
    }
    assert_eq!(call("c4".to_owned(), "in_progress"), "text");
    assert_eq!(call("c0".to_owned(), "completed"), "image");
    assert_eq!(call("c5".to_owned(), "in_progress"), "image");
}

#[test]
fn a_call_with_too_many_blocks_says_so() {
    let mut v2 = Translator::default();
    let block = json!({"type": "content", "content": {"type": "text", "text": "x"}});
    let call = json!({"sessionUpdate": "tool_call_update", "toolCallId": "c1",
        "content": vec![block; 300]});
    let shown = told(&mut v2, call).remove(0);
    let shown = shown["content"].as_array().unwrap();
    assert_eq!(shown.len(), 257);
    assert_eq!(
        shown[256]["content"]["text"],
        "[more content left out: too much to keep]"
    );
}

/// A shutdown while an agent considers the v2 offer starts nothing after it.
#[tokio::test]
async fn a_shutdown_during_the_v2_offer_starts_no_v1_agent() {
    let dir = tempfile::tempdir().unwrap();
    let (runtime, versions, _events) = offering(dir.path(), &json!({"only_v1": "silent"}));
    let runtime = Arc::new(runtime);
    let starting = tokio::spawn({
        let runtime = Arc::clone(&runtime);
        async move { runtime.start(start("h1", None)).await }
    });
    eventually(|| versions() == [2]).await;
    runtime.shutdown().await;
    assert!(starting.await.unwrap().is_err());
    assert_eq!(versions(), [2]);
}

/// An agent that was cancelled before it began says it is idle. That is the
/// end of it, so a later cancelled end is the next prompt's own.
#[test]
fn an_idle_that_ends_nothing_still_ends_a_cancel() {
    let mut v2 = Translator::default();
    prompt(&mut v2);
    let mut first = taken(&mut v2, "u1");
    v2.cancel("s");
    assert!(first.try_recv().is_ok());
    agent_stops(&mut v2, "cancelled");
    prompt(&mut v2);
    let mut second = taken(&mut v2, "u2");
    agent_state(&mut v2, "running");
    agent_stops(&mut v2, "cancelled");
    assert_eq!(
        second.try_recv().unwrap().0,
        Ok(json!({"stopReason": "cancelled"}))
    );
}

#[test]
fn a_prompt_taken_after_its_session_closed_is_answered() {
    let mut v2 = Translator::default();
    prompt(&mut v2);
    v2.retain(|_| false);
    assert_eq!(
        taken(&mut v2, "u1").try_recv().unwrap().0,
        Ok(json!({"stopReason": "cancelled"}))
    );
}

#[test]
fn a_terminal_updates_extension_fields_go_on() {
    let mut v2 = Translator::default();
    let call = json!({"sessionUpdate": "tool_call_update", "toolCallId": "c1",
        "status": "in_progress", "content": [{"type": "terminal", "terminalId": "t1"}]});
    told(&mut v2, call);
    let exited = json!({"sessionUpdate": "terminal_update", "terminalId": "t1",
        "exitStatus": {"exitCode": 0}, "_meta": {"x": "kept"}});
    assert_eq!(told(&mut v2, exited)[0]["_meta"], json!({"x": "kept"}));
}

/// An agent need not say how a call it was stopped in ended.
#[test]
fn calls_left_unfinished_make_room_for_new_ones() {
    let mut v2 = Translator::default();
    let call = |id: &str| {
        json!({"sessionUpdate": "tool_call_update", "toolCallId": id, "status": "in_progress",
            "content": [{"type": "content",
                "content": {"type": "image", "mimeType": "image/png", "data": "a".repeat(15 << 20)}}]})
    };
    agent_state(&mut v2, "running");
    for id in ["c1", "c2", "c3", "c4"] {
        told(&mut v2, call(id));
    }
    agent_stops(&mut v2, "cancelled");
    agent_state(&mut v2, "running");
    let shown = told(&mut v2, call("c5")).remove(0);
    assert_eq!(shown["content"][0]["content"]["type"], "image");
}

/// The terminals of calls left unfinished make room too.
#[test]
fn terminals_of_unfinished_calls_make_room_for_new_ones() {
    let mut v2 = Translator::default();
    let call = |call: usize, terminal: usize| {
        json!({"sessionUpdate": "tool_call_update", "toolCallId": format!("c{call}"),
            "status": "in_progress",
            "content": [{"type": "terminal", "terminalId": format!("t{terminal}")}]})
    };
    let output = |terminal: usize| {
        json!({"sessionUpdate": "terminal_output_chunk", "terminalId": format!("t{terminal}"),
            "data": "aGk="})
    };
    agent_state(&mut v2, "running");
    for n in 0..1024 {
        told(&mut v2, call(n % 1000, n));
        told(&mut v2, output(n));
    }
    agent_stops(&mut v2, "cancelled");
    agent_state(&mut v2, "running");
    told(&mut v2, call(2000, 2000));
    let shown = told(&mut v2, output(2000)).remove(0);
    assert_eq!(shown["toolCallId"], "c2000");
}

/// What the agent sent after the end of its work must not overtake the answer.
#[tokio::test]
async fn what_follows_an_answer_waits_until_it_is_in_line() {
    for early in [false, true] {
        let mut v2 = Translator::default();
        let say = |state: &str| json!({"sessionId": "s", "update": {"sessionUpdate": "state_update", "state": state}});
        v2.update(say("running"));
        let (reply, answer) = oneshot::channel();
        let mut opened = if early {
            // The answer to the prompt comes after the work it started.
            v2.update(
                json!({"sessionId": "s", "update": {"sessionUpdate": "user_message",
                "messageId": "u1", "content": []}}),
            );
            v2.update(say("idle"));
            assert!(v2.opened("s").is_empty());
            v2.prompt_taken("s", &json!({"messageId": "u1"}), reply)
                .unwrap()
        } else {
            assert!(
                v2.prompt_taken("s", &json!({"messageId": "u1"}), reply)
                    .is_none()
            );
            v2.update(say("idle"));
            v2.opened("s").pop().unwrap()
        };
        assert!(v2.opened("s").is_empty());
        let (outcome, turnstile) = answer.await.unwrap();
        assert_eq!(outcome.unwrap()["stopReason"], "end_turn");
        assert_eq!(opened.try_recv(), Err(oneshot::error::TryRecvError::Empty));
        drop(turnstile);
        assert_eq!(opened.try_recv(), Err(oneshot::error::TryRecvError::Closed));
    }
}

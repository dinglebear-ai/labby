//! ACP v1 client conformance: the host's side of the protocol, checked
//! against a scripted agent (`mock_acp_agent.py`) that records every line the
//! host writes.
//!
//! The official ACP Test Compatibility Kit (`agentclientprotocol/acp-tck`)
//! drives agents, and the host is a client, so these tests take the client
//! requirements from the ACP Java SDK's protocol-conformance roster instead.
//! Each test names the roster IDs it checks; the disposition of every client
//! requirement in that roster is in
//! `tools/verification/conformance/acp/client-requirements.json`, which
//! `scripts/ci/test_acp_client_conformance.py` keeps in step with this file
//! and `session_tests.rs`.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::Duration;

use ahp_types::state::SessionLifecycle;
use serde_json::{Value, json};
use tokio::sync::mpsc;

use super::*;
use crate::accounts::{Accounts, SecretSealer};
use crate::host::{Connection, Host, Limits, agent_info};
use crate::map::AcpMapper;
use crate::store::SqliteSessionStore;
use crate::{OwnerId, SecretValue, SessionStore as _};

pub(super) const MOCK_AGENT: &str = include_str!("mock_acp_agent.py");

/// The mock agent in `dir`, behaving as `profile` says, and its transcript.
fn mock_agent(dir: &std::path::Path, profile: &Value) -> (LaunchSpec, PathBuf) {
    scripted_agent(dir, MOCK_AGENT, profile)
}

/// [`mock_agent`] with another script, which takes the same environment.
pub(super) fn scripted_agent(
    dir: &std::path::Path,
    agent: &str,
    profile: &Value,
) -> (LaunchSpec, PathBuf) {
    let script = dir.join("mock_acp_agent.py");
    std::fs::write(&script, agent).unwrap();
    let transcript = dir.join("transcript.jsonl");
    let mut env = BTreeMap::new();
    env.insert("MOCK_ACP_PROFILE".to_owned(), profile.to_string());
    env.insert(
        "MOCK_ACP_TRANSCRIPT".to_owned(),
        transcript.to_string_lossy().into_owned(),
    );
    let spec = LaunchSpec {
        command: "python3".into(),
        args: vec![script.to_string_lossy().into_owned()],
        env,
    };
    (spec, transcript)
}

/// Every line a host wrote to a mock agent, raw, in order.
fn recorded(transcript: &std::path::Path) -> Vec<String> {
    std::fs::read_to_string(transcript)
        .unwrap_or_default()
        .lines()
        .map(|line| serde_json::from_str::<String>(line).expect("recorded line"))
        .collect()
}

struct Mock {
    runtime: Arc<AcpProviderRuntime>,
    events: mpsc::Receiver<ProviderEvent>,
    transcript: PathBuf,
    _dir: tempfile::TempDir,
}

impl Mock {
    fn new(profile: Value) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let (spec, transcript) = mock_agent(dir.path(), &profile);
        let config = ProviderConfig {
            claude: spec.clone(),
            codex: spec,
            custom: Default::default(),
            initialize_timeout: Duration::from_secs(10),
            open_timeout: Duration::from_secs(60),
            answer_timeout: Duration::from_secs(5),
            close_timeout: Duration::from_secs(4),
            shutdown_grace: Duration::from_millis(500),
            acp_v2: false,
        };
        let (sink, events) = mpsc::channel(64);
        Self {
            runtime: Arc::new(AcpProviderRuntime::new(config, sink)),
            events,
            transcript,
            _dir: dir,
        }
    }

    /// Every line the host wrote, raw, in order.
    fn raw_lines(&self) -> Vec<String> {
        recorded(&self.transcript)
    }

    fn messages(&self) -> Vec<Value> {
        self.raw_lines()
            .iter()
            .map(|line| serde_json::from_str(line).expect("the host writes JSON"))
            .collect()
    }

    fn sent(&self, method: &str) -> Vec<Value> {
        self.messages()
            .into_iter()
            .filter(|message| message["method"] == method)
            .collect()
    }

    fn assert_never_sent(&self, method: &str) {
        assert_eq!(self.sent(method).len(), 0, "the host sent {method}");
    }

    /// The host's answer to the agent request with this id.
    fn answer(&self, id: &str) -> Option<Value> {
        self.messages()
            .into_iter()
            .find(|message| message.get("method").is_none() && message["id"] == id)
    }

    async fn start(&self, session: &str, resume: Option<&str>) -> Result<StartedSession> {
        self.runtime
            .start(StartSession {
                session_id: SessionId::new(session),
                owner: OwnerId::new("jake"),
                provider: ProviderKind::Codex,
                account: AccountLaunch {
                    account_id: AccountId::new("a1"),
                    env: BTreeMap::new(),
                },
                cwd: PathBuf::from("/tmp"),
                additional_directories: Vec::new(),
                mcp_servers: vec![McpEndpoint {
                    name: "labby-session".into(),
                    url: "http://127.0.0.1:1/mcp".into(),
                    bearer: SecretValue::new("not-a-real-token"),
                }],
                resume: resume.map(str::to_owned),
                fork: None,
                extras: crate::SessionExtras::default(),
            })
            .await
    }

    /// One prompt turn, failed rather than left hanging if the agent never
    /// gets the answers it waits for.
    async fn prompt(&self, session: &str) -> Value {
        let session = SessionId::new(session);
        let turn = self
            .runtime
            .request(&session, "session/prompt", json!({ "prompt": [] }));
        tokio::time::timeout(Duration::from_secs(10), turn)
            .await
            .expect("the turn ends: every agent request was answered")
            .unwrap()
    }

    async fn next_request(&mut self) -> (Value, String) {
        loop {
            let event = tokio::time::timeout(Duration::from_secs(10), self.events.recv())
                .await
                .expect("event in time")
                .expect("sink open");
            if let ProviderEvent::Request {
                request_id, method, ..
            } = event
            {
                return (request_id, method);
            }
        }
    }
}

fn capabilities(agent: Value) -> Value {
    json!({ "initialize": { "protocolVersion": 1, "agentCapabilities": agent } })
}

pub(super) async fn eventually(mut check: impl FnMut() -> bool) {
    for _ in 0..100 {
        if check() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(check(), "condition not met in time");
}

/// ACP-V1-INIT-CLIENT-INITIALIZE-FIRST, ACP-V1-SETUP-INIT-BEFORE-SESSION,
/// ACP-V1-INIT-REQUEST-LATEST-VERSION, ACP-V1-INIT-IMPLEMENTATION-INFO,
/// ACP-V1-INIT-CLIENT-SPECIFY-CAPABILITIES, ACP-V1-SCHEMA-INITIALIZE-SHAPE,
/// ACP-V1-SCHEMA-NEW-SESSION-SHAPE, ACP-V1-SETUP-CWD-ABSOLUTE,
/// ACP-V1-OVERVIEW-ABSOLUTE-PATHS, ACP-V1-PROMPT-INIT-AND-SETUP-FIRST,
/// ACP-V1-SCHEMA-PROMPT-SHAPE
#[tokio::test]
async fn initializes_first_then_opens_absolute_sessions_then_prompts() {
    let mock = Mock::new(capabilities(json!({ "mcpCapabilities": { "http": true } })));
    mock.start("h1", None).await.unwrap();
    mock.runtime
        .request(
            &SessionId::new("h1"),
            "session/prompt",
            json!({ "prompt": [{ "type": "text", "text": "hi" }] }),
        )
        .await
        .unwrap();
    let messages = mock.messages();
    let methods: Vec<_> = messages
        .iter()
        .filter_map(|message| message["method"].as_str())
        .collect();
    assert_eq!(methods, ["initialize", "session/new", "session/prompt"]);
    let init = &messages[0]["params"];
    assert_eq!(
        init["protocolVersion"], 1,
        "the latest version the host speaks"
    );
    assert_eq!(init["clientInfo"]["name"], "labby-agent-host");
    assert!(init["clientInfo"]["version"].is_string());
    let caps = &init["clientCapabilities"];
    assert!(caps.is_object(), "the host states its capabilities");
    assert_eq!(caps["terminal"], false);
    let new = &messages[1]["params"];
    assert!(PathBuf::from(new["cwd"].as_str().unwrap()).is_absolute());
    assert!(new["mcpServers"].is_array());
    let prompt = &messages[2]["params"];
    assert_eq!(prompt["sessionId"], "s-1");
    assert!(prompt["prompt"].is_array());
}

/// ACP-V1-SETUP-CWD-ABSOLUTE: a relative working directory never reaches the
/// agent.
#[tokio::test]
async fn refuses_a_relative_working_directory() {
    let mock = Mock::new(capabilities(json!({})));
    let started = mock
        .runtime
        .start(StartSession {
            session_id: SessionId::new("h1"),
            owner: OwnerId::new("jake"),
            provider: ProviderKind::Codex,
            account: AccountLaunch {
                account_id: AccountId::new("a1"),
                env: BTreeMap::new(),
            },
            cwd: PathBuf::from("relative/dir"),
            additional_directories: Vec::new(),
            mcp_servers: Vec::new(),
            resume: None,
            fork: None,
            extras: crate::SessionExtras::default(),
        })
        .await;
    assert!(matches!(started, Err(AgentHostError::InvalidRequest(_))));
    mock.assert_never_sent("session/new");
}

/// ACP-V1-INIT-CLIENT-UNSUPPORTED-VERSION, ACP-V1-INIT-VERSION-AGREEMENT: the
/// host closes the connection when the agent picks a version it does not
/// speak, and opens no session on it.
#[tokio::test]
async fn closes_the_connection_on_an_unsupported_version() {
    let mock =
        Mock::new(json!({ "initialize": { "protocolVersion": 99, "agentCapabilities": {} } }));
    let error = mock.start("h1", None).await.unwrap_err();
    assert!(error.to_string().contains("version"), "{error}");
    mock.assert_never_sent("session/new");
    assert!(
        lock(&mock.runtime.processes).is_empty(),
        "the adapter is stopped"
    );
}

/// ACP-V1-SETUP-CLIENT-NO-LOAD-WITHOUT-CAPABILITY,
/// ACP-V1-SETUP-CLIENT-NO-RESUME-WITHOUT-CAPABILITY,
/// ACP-V1-INIT-OMITTED-UNSUPPORTED
#[tokio::test]
async fn neither_loads_nor_resumes_without_the_capability() {
    let mock = Mock::new(capabilities(json!({})));
    let error = mock.start("h1", Some("old")).await.unwrap_err();
    assert!(
        matches!(error, AgentHostError::InvalidRequest(_)),
        "{error}"
    );
    mock.assert_never_sent("session/load");
    mock.assert_never_sent("session/resume");
}

/// ACP-V1-SETUP-CLIENT-CHECK-LOADSESSION, ACP-V1-SETUP-LOAD-REQUEST-CONTENTS,
/// ACP-V1-SCHEMA-LOAD-SESSION-SHAPE
#[tokio::test]
async fn loads_with_session_id_cwd_and_mcp_servers() {
    let mock = Mock::new(capabilities(
        json!({ "loadSession": true, "mcpCapabilities": { "http": true } }),
    ));
    mock.start("h1", Some("old")).await.unwrap();
    let load = &mock.sent("session/load")[0]["params"];
    assert_eq!(load["sessionId"], "old");
    assert!(PathBuf::from(load["cwd"].as_str().unwrap()).is_absolute());
    assert_eq!(load["mcpServers"][0]["type"], "http");
    mock.assert_never_sent("session/resume");
}

/// ACP-V1-SETUP-CLIENT-CHECK-RESUME, ACP-V1-SETUP-RESUME-REQUEST-CONTENTS,
/// ACP-V1-SCHEMA-RESUME-SESSION-SHAPE
#[tokio::test]
async fn resumes_with_session_id_and_cwd_when_advertised() {
    let mock = Mock::new(capabilities(
        json!({ "sessionCapabilities": { "resume": {} } }),
    ));
    mock.start("h1", Some("old")).await.unwrap();
    let resume = &mock.sent("session/resume")[0]["params"];
    assert_eq!(resume["sessionId"], "old");
    assert!(PathBuf::from(resume["cwd"].as_str().unwrap()).is_absolute());
    mock.assert_never_sent("session/load");
}

/// ACP-V1-SETUP-CLIENT-CHECK-CLOSE, ACP-V1-SETUP-CLIENT-NO-CLOSE-WITHOUT-CAPABILITY,
/// ACP-V1-SETUP-CLOSE-REQUEST, ACP-V1-SCHEMA-CLOSE-SESSION-SHAPE,
/// ACP-V1-SCHEMA-CANCEL-NOTIFICATION-SHAPE
#[tokio::test]
async fn closes_only_when_advertised() {
    let without = Mock::new(capabilities(json!({})));
    without.start("h1", None).await.unwrap();
    without.runtime.close(&SessionId::new("h1")).await.unwrap();
    without.assert_never_sent("session/close");
    let cancel = &without.sent("session/cancel")[0];
    assert!(
        cancel.get("id").is_none(),
        "session/cancel is a notification"
    );
    assert_eq!(cancel["params"]["sessionId"], "s-1");

    let with = Mock::new(capabilities(
        json!({ "sessionCapabilities": { "close": {} } }),
    ));
    with.start("h1", None).await.unwrap();
    with.runtime.close(&SessionId::new("h1")).await.unwrap();
    assert_eq!(
        with.sent("session/close")[0]["params"],
        json!({ "sessionId": "s-1" })
    );
}

/// ACP-V1-LIST-INIT-FIRST, ACP-V1-LIST-CLIENT-CHECK-CAPABILITY,
/// ACP-V1-LIST-CLIENT-NO-LIST-WITHOUT-CAPABILITY, ACP-V1-SCHEMA-LIST-SESSIONS-SHAPE
#[tokio::test]
async fn lists_only_when_advertised() {
    let account = AccountLaunch {
        account_id: AccountId::new("a1"),
        env: BTreeMap::new(),
    };
    let without = Mock::new(capabilities(json!({})));
    let listed = without
        .runtime
        .list_sessions(ProviderKind::Codex, &account, json!({ "cwd": "/tmp" }))
        .await;
    assert!(matches!(listed, Err(AgentHostError::InvalidRequest(_))));
    assert_eq!(without.messages()[0]["method"], "initialize");
    without.assert_never_sent("session/list");

    let with = Mock::new(capabilities(
        json!({ "sessionCapabilities": { "list": {} } }),
    ));
    let listed = with
        .runtime
        .list_sessions(ProviderKind::Codex, &account, json!({ "cwd": "/tmp" }))
        .await
        .unwrap();
    assert_eq!(listed, json!({ "sessions": [] }));
    let methods: Vec<_> = with
        .messages()
        .into_iter()
        .filter_map(|message| message["method"].as_str().map(str::to_owned))
        .collect();
    assert_eq!(methods, ["initialize", "session/list"]);
}

/// ACP-V1-SETUP-CLIENT-CHECK-MCP-TRANSPORT, ACP-V1-SCHEMA-MCP-SERVER-VARIANTS:
/// Labby's MCP endpoints are HTTP, so they go only to an agent that accepts
/// HTTP MCP servers.
#[tokio::test]
async fn sends_http_mcp_servers_only_when_advertised() {
    let without = Mock::new(capabilities(json!({})));
    without.start("h1", None).await.unwrap();
    assert_eq!(
        without.sent("session/new")[0]["params"]["mcpServers"],
        json!([])
    );

    let with = Mock::new(capabilities(json!({ "mcpCapabilities": { "http": true } })));
    with.start("h1", None).await.unwrap();
    let server = &with.sent("session/new")[0]["params"]["mcpServers"][0];
    assert_eq!(server["type"], "http");
    assert_eq!(server["name"], "labby-session");
    assert_eq!(server["url"], "http://127.0.0.1:1/mcp");
    assert_eq!(server["headers"][0]["name"], "Authorization");
}

/// ACP-V1-PROMPT-CLIENT-RESPOND-PENDING-PERMISSIONS, ACP-V1-PROMPT-CLIENT-CANCEL-MAY,
/// ACP-V1-JSONRPC-RESPONSE-SAME-ID, ACP-V1-JSONRPC-RESPONSE-ID-ECHO,
/// ACP-V1-JSONRPC-RESULT-XOR-ERROR, ACP-V1-JSONRPC-RESULT-ON-SUCCESS,
/// ACP-V1-JSONRPC-RESPONSE-REQUIRED, ACP-V1-SCHEMA-REQUEST-PERMISSION-SHAPE
#[tokio::test]
async fn cancel_answers_pending_permission_requests_as_cancelled() {
    let mut mock = Mock::new(json!({
        "initialize": { "protocolVersion": 1, "agentCapabilities": {} },
        "prompt_requests": [{
            "method": "session/request_permission",
            "params": {
                "toolCall": { "toolCallId": "t1" },
                "options": [{ "optionId": "allow", "name": "Allow", "kind": "allow_once" }]
            }
        }],
        "hold_turn": true
    }));
    mock.start("h1", None).await.unwrap();
    let runtime = Arc::clone(&mock.runtime);
    let turn = tokio::spawn(async move {
        runtime
            .request(
                &SessionId::new("h1"),
                "session/prompt",
                json!({ "prompt": [] }),
            )
            .await
    });
    let (request_id, method) = mock.next_request().await;
    assert_eq!(method, "session/request_permission");
    assert_eq!(request_id, "agent-0", "a string id reaches the host intact");
    mock.runtime
        .notify(&SessionId::new("h1"), "session/cancel", json!({}))
        .await
        .unwrap();
    let result = turn.await.unwrap().unwrap();
    assert_eq!(result["stopReason"], "cancelled");
    let answer = mock
        .answer("agent-0")
        .expect("the permission request is answered");
    assert_eq!(answer["jsonrpc"], "2.0");
    assert_eq!(
        answer["result"],
        json!({ "outcome": { "outcome": "cancelled" } })
    );
    assert!(answer.get("error").is_none());
}

/// ACP-V1-EXT-UNKNOWN-METHOD-NOT-FOUND, ACP-V1-JSONRPC-ERROR-MEMBER-ON-ERROR,
/// ACP-V1-JSONRPC-ERROR-CODE-INTEGER, ACP-V1-JSONRPC-ERROR-RESPONSE-CONTAINS-ERROR,
/// ACP-V1-SCHEMA-ERROR-OBJECT, ACP-V1-INIT-OMITTED-UNSUPPORTED: the host
/// offers neither the file system nor terminals, so it answers those methods
/// with "Method not found" itself instead of leaving the agent waiting.
#[tokio::test]
async fn answers_unoffered_client_methods_with_method_not_found() {
    let mock = Mock::new(json!({
        "initialize": { "protocolVersion": 1, "agentCapabilities": {} },
        "prompt_requests": [
            { "method": "fs/read_text_file", "params": { "path": "/etc/hosts" } },
            { "method": "terminal/create", "params": { "command": "ls" } }
        ]
    }));
    mock.start("h1", None).await.unwrap();
    let result = mock.prompt("h1").await;
    assert_eq!(result["stopReason"], "end_turn");
    for id in ["agent-0", "agent-1"] {
        let answer = mock.answer(id).expect("answered");
        assert_eq!(answer["error"]["code"], -32601, "{answer}");
        assert!(answer["error"]["message"].is_string());
        assert!(answer.get("result").is_none());
    }
}

/// ACP-V1-ELIC-CLIENT-UNADVERTISED-MODE-INVALID-PARAMS
#[tokio::test]
async fn refuses_an_elicitation_mode_it_did_not_advertise() {
    let mock = Mock::new(json!({
        "initialize": { "protocolVersion": 1, "agentCapabilities": {} },
        "prompt_requests": [{
            "method": "elicitation/create",
            "params": { "mode": "telepathy", "message": "?" }
        }]
    }));
    mock.start("h1", None).await.unwrap();
    mock.prompt("h1").await;
    assert_eq!(mock.answer("agent-0").unwrap()["error"]["code"], -32602);
}

/// ACP-V1-JSONRPC-NO-REPLY-TO-NOTIFICATION, ACP-V1-EXT-IGNORE-UNKNOWN-NOTIFICATIONS
#[tokio::test]
async fn never_answers_notifications_and_survives_unknown_ones() {
    let mock = Mock::new(json!({
        "initialize": { "protocolVersion": 1, "agentCapabilities": {} },
        "prompt_notifications": [
            { "method": "_vendor/progress", "params": { "x": 1 } },
            { "method": "session/update", "params": { "update": { "sessionUpdate": "agent_message_chunk", "content": { "type": "text", "text": "hi" } } } }
        ]
    }));
    mock.start("h1", None).await.unwrap();
    mock.prompt("h1").await;
    // The session still works after an unknown notification.
    mock.prompt("h1").await;
    let replies = mock
        .messages()
        .into_iter()
        .filter(|message| message.get("method").is_none())
        .count();
    assert_eq!(replies, 0, "the host replied to a notification");
}

/// ACP-V1-TRANSPORT-CLIENT-STDIN-ONLY-ACP, ACP-V1-TRANSPORT-STDIO-NEWLINE-DELIMITED,
/// ACP-V1-TRANSPORT-UTF8, ACP-V1-JSONRPC-VERSION-MEMBER, ACP-V1-JSONRPC-ID-TYPE,
/// ACP-V1-JSONRPC-ID-NOT-NULL, ACP-V1-JSONRPC-ID-NO-FRACTION,
/// ACP-V1-JSONRPC-PARAMS-STRUCTURED, ACP-V1-JSONRPC-RPC-PREFIX-RESERVED,
/// ACP-V1-EXT-NO-ROOT-CUSTOM-FIELDS, ACP-V1-TRANSPORT-STDIO-SHOULD
#[tokio::test]
async fn writes_only_one_json_rpc_message_per_line() {
    let mut mock = Mock::new(json!({
        "initialize": {
            "protocolVersion": 1,
            "agentCapabilities": { "loadSession": true, "sessionCapabilities": { "close": {}, "list": {} } }
        },
        "prompt_requests": [{
            "method": "session/request_permission",
            "params": { "toolCall": { "toolCallId": "t1" }, "options": [] }
        }],
        "hold_turn": true
    }));
    mock.start("h1", None).await.unwrap();
    mock.start("h2", Some("old")).await.unwrap();
    let runtime = Arc::clone(&mock.runtime);
    let turn = tokio::spawn(async move {
        runtime
            .request(
                &SessionId::new("h1"),
                "session/prompt",
                json!({ "prompt": [{ "type": "text", "text": "line one\nline two ✓" }] }),
            )
            .await
    });
    let (request_id, _) = mock.next_request().await;
    mock.runtime
        .respond(
            &SessionId::new("h1"),
            request_id,
            Ok(json!({ "outcome": { "outcome": "selected", "optionId": "allow" } })),
        )
        .await
        .unwrap();
    mock.runtime
        .notify(&SessionId::new("h1"), "session/cancel", json!({}))
        .await
        .unwrap();
    turn.await.unwrap().unwrap();
    mock.runtime.close(&SessionId::new("h1")).await.unwrap();
    let account = AccountLaunch {
        account_id: AccountId::new("a1"),
        env: BTreeMap::new(),
    };
    mock.runtime
        .list_sessions(ProviderKind::Codex, &account, json!({ "cwd": "/tmp" }))
        .await
        .unwrap();
    let lines = mock.raw_lines();
    assert!(lines.len() >= 8, "{lines:?}");
    let allowed = ["jsonrpc", "id", "method", "params", "result", "error"];
    for line in &lines {
        assert!(line.ends_with('\n'));
        let body = line.trim_end_matches('\n');
        assert!(!body.contains('\n') && !body.contains('\r'), "{body}");
        let message: Value = serde_json::from_str(body).expect("one JSON value per line");
        let object = message.as_object().expect("a JSON-RPC object");
        assert_eq!(message["jsonrpc"], "2.0");
        for key in object.keys() {
            assert!(allowed.contains(&key.as_str()), "custom root field {key}");
        }
        if let Some(method) = message["method"].as_str() {
            assert!(!method.starts_with("rpc."));
            if let Some(params) = message.get("params") {
                assert!(params.is_object() || params.is_array());
            }
        }
        if let Some(id) = message.get("id") {
            assert!(!id.is_null());
            assert!(
                id.is_string() || id.as_u64().is_some() || id.as_i64().is_some(),
                "{id}"
            );
        }
    }
    let ids: Vec<_> = mock
        .messages()
        .into_iter()
        .filter(|message| message.get("method").is_some() && message.get("id").is_some())
        .map(|message| message["id"].clone())
        .collect();
    let mut unique: Vec<String> = ids.iter().map(Value::to_string).collect();
    unique.sort();
    unique.dedup();
    assert_eq!(ids.len(), unique.len(), "request ids are not reused");
    eventually(|| mock.answer("agent-0").is_some()).await;
}

/// ACP-V1-PROMPT-CLIENT-RESTRICT-CONTENT, ACP-V1-SCHEMA-CONTENT-BLOCK-VARIANTS,
/// ACP-V1-PROMPT-CLIENT-CONTEXT-BLOCKS-MAY: images, audio and embedded files
/// reach only an agent that accepts them; text and resource links always do.
#[tokio::test]
async fn prompts_only_carry_content_the_agent_accepts() {
    let blocks = json!([
        { "type": "text", "text": "look" },
        { "type": "resource_link", "uri": "file:///tmp/a.txt", "name": "a.txt" },
        { "type": "image", "mimeType": "image/png", "data": "AAAA" },
        { "type": "resource", "resource": { "uri": "attachment:a", "mimeType": "text/plain", "blob": "AAAA" } }
    ]);
    let plain = Mock::new(capabilities(json!({})));
    plain.start("h1", None).await.unwrap();
    let refused = plain
        .runtime
        .request(
            &SessionId::new("h1"),
            "session/prompt",
            json!({ "prompt": blocks }),
        )
        .await;
    assert!(
        matches!(refused, Err(AgentHostError::InvalidRequest(_))),
        "{refused:?}"
    );
    plain.assert_never_sent("session/prompt");
    plain
        .runtime
        .request(
            &SessionId::new("h1"),
            "session/prompt",
            json!({ "prompt": [blocks[0].clone(), blocks[1].clone()] }),
        )
        .await
        .unwrap();

    let rich = Mock::new(capabilities(
        json!({ "promptCapabilities": { "image": true, "embeddedContext": true } }),
    ));
    rich.start("h1", None).await.unwrap();
    rich.runtime
        .request(
            &SessionId::new("h1"),
            "session/prompt",
            json!({ "prompt": blocks }),
        )
        .await
        .unwrap();
    let sent = &rich.sent("session/prompt")[0]["params"]["prompt"];
    assert_eq!(sent.as_array().map(Vec::len), Some(4));
}

/// Refuses to seal: a custom agent has no account, and its session no secrets.
pub(super) struct NoSecrets;

impl SecretSealer for NoSecrets {
    fn seal(&self, _: &[u8], _: &[u8]) -> Result<Vec<u8>> {
        Err(AgentHostError::Forbidden)
    }

    fn open(&self, _: &[u8], _: &[u8]) -> Result<SecretValue> {
        Err(AgentHostError::Forbidden)
    }
}

/// The whole host as Labby builds it, serving one custom agent to one AHP
/// client.
pub(super) struct CustomAgent {
    conn: Connection,
    transcript: PathBuf,
    pub(super) runtime: Arc<AcpProviderRuntime>,
    pub(super) accounts: Accounts,
    pub(super) dispatcher: crate::host::Dispatcher,
    pub(super) chat: String,
    next_id: i64,
    _dir: tempfile::TempDir,
}

impl CustomAgent {
    pub(super) const SESSION: &'static str = "ahp-session:/e2e";

    pub(super) async fn start(profile: Value) -> Self {
        Self::start_as(MOCK_AGENT, profile, false).await
    }

    /// An agent that runs `script`, on a host that offers ACP v2 or not.
    pub(super) async fn start_as(script: &str, profile: Value, acp_v2: bool) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let (spec, transcript) = scripted_agent(dir.path(), script, &profile);
        Self::run(dir, spec, transcript, acp_v2).await
    }

    /// [`Self::start_as`] for ACP v1, with a session that brings `acp` of its
    /// own.
    pub(super) async fn start_v1(script: &str, profile: Value, acp: Value) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let (spec, transcript) = scripted_agent(dir.path(), script, &profile);
        let limit = Duration::from_mins(1);
        Self::run_with(dir, spec, transcript, false, acp, limit).await
    }

    /// [`Self::start_as`] for ACP v2, with a session that brings `acp` of its
    /// own and an agent that goes back within `limit`.
    pub(super) async fn start_v2(
        script: &str,
        profile: Value,
        acp: Value,
        limit: Duration,
    ) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let (spec, transcript) = scripted_agent(dir.path(), script, &profile);
        Self::run_with(dir, spec, transcript, true, acp, limit).await
    }

    pub(super) async fn run(
        dir: tempfile::TempDir,
        spec: LaunchSpec,
        transcript: PathBuf,
        acp_v2: bool,
    ) -> Self {
        let limit = Duration::from_mins(1);
        Self::run_with(dir, spec, transcript, acp_v2, json!({}), limit).await
    }

    async fn run_with(
        dir: tempfile::TempDir,
        spec: LaunchSpec,
        transcript: PathBuf,
        acp_v2: bool,
        acp: Value,
        rewind_timeout: Duration,
    ) -> Self {
        let provider = ProviderKind::from_name("helper").unwrap();
        let config = ProviderConfig {
            custom: BTreeMap::from([("helper".to_owned(), spec)]),
            shutdown_grace: Duration::from_millis(500),
            acp_v2,
            ..ProviderConfig::default()
        };
        let (sink, events) = mpsc::channel(64);
        let runtime = Arc::new(AcpProviderRuntime::new(config, sink.clone()));
        let accounts = Accounts::memory(dir.path().join("codex"), Arc::new(NoSecrets)).unwrap();
        let host = Host::with_agents(
            Limits::default(),
            agent_info(provider, "Helper", "Helper over ACP")
                .into_iter()
                .collect(),
            SqliteSessionStore::memory().unwrap(),
            Arc::clone(&runtime),
            accounts.clone(),
            AcpMapper::new(sink).with_rewind_timeout(rewind_timeout),
        );
        drop(host.run_provider_events(events));
        let mut agent = Self {
            conn: host.connect(OwnerId::new("jake")),
            transcript,
            runtime,
            accounts,
            dispatcher: host.dispatcher(),
            chat: String::new(),
            next_id: 0,
            _dir: dir,
        };
        let root = agent
            .call(
                "initialize",
                json!({"channel": "ahp-root://", "protocolVersions": ["1.1.0"], "clientId": "c1",
                    "initialSubscriptions": ["ahp-root://"]}),
            )
            .await;
        assert!(
            root.to_string().contains("\"provider\":\"helper\""),
            "the client is offered the agent: {root}"
        );
        let created = agent
            .call(
                "createSession",
                json!({"channel": Self::SESSION, "provider": "helper", "workingDirectories": ["file:///tmp"],
                    "_meta": {"acp": acp}}),
            )
            .await;
        assert!(created.get("error").is_none(), "{created}");
        let snapshot = agent
            .call("subscribe", json!({"channel": Self::SESSION}))
            .await;
        snapshot["result"]["snapshot"]["state"]["defaultChat"]
            .as_str()
            .expect("a default chat")
            .clone_into(&mut agent.chat);
        // As a client does, wait until the session takes a message.
        let dispatcher = agent.dispatcher.clone();
        eventually(|| {
            dispatcher
                .session_state(Self::SESSION)
                .is_some_and(|state| state.lifecycle == SessionLifecycle::Ready)
        })
        .await;
        agent
    }

    async fn receive(&mut self) -> Value {
        let text = tokio::time::timeout(Duration::from_secs(10), self.conn.outbound.recv())
            .await
            .expect("a message in time")
            .expect("connection open");
        serde_json::from_str(&text).unwrap()
    }

    pub(super) async fn call(&mut self, method: &str, params: Value) -> Value {
        self.next_id += 1;
        let id = self.next_id;
        let message = json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params});
        self.conn.inbound.send(message.to_string()).await.unwrap();
        loop {
            let message = self.receive().await;
            if message["id"] == id {
                return message;
            }
        }
    }

    /// Send an action, and return why the host rejected it, if it did.
    pub(super) async fn dispatch(&mut self, channel: &str, action: Value) -> Option<String> {
        self.next_id += 1;
        let seq = self.next_id;
        let params = json!({"channel": channel, "clientSeq": seq, "action": action});
        let message = json!({"jsonrpc": "2.0", "method": "dispatchAction", "params": params});
        self.conn.inbound.send(message.to_string()).await.unwrap();
        loop {
            let message = self.receive().await;
            if message["params"]["origin"]["clientSeq"] == seq {
                return message["params"]["rejectionReason"]
                    .as_str()
                    .map(str::to_owned);
            }
        }
    }

    pub(super) async fn set(&mut self, config: Value) -> Option<String> {
        self.dispatch(
            Self::SESSION,
            json!({"type": "session/configChanged", "config": config}),
        )
        .await
    }

    pub(super) fn setting(&self, key: &str) -> Option<Value> {
        Self::setting_of(&self.dispatcher, key)
    }

    fn setting_of(dispatcher: &crate::host::Dispatcher, key: &str) -> Option<Value> {
        let state = dispatcher.session_state(Self::SESSION)?;
        state.config?.values.get(key).cloned()
    }

    /// The params of every message with this method, in order.
    pub(super) fn sent(&self, method: &str) -> Vec<Value> {
        let messages = self.messages().into_iter();
        messages
            .filter(|message| message["method"] == method)
            .map(|message| message["params"].clone())
            .collect()
    }

    /// Every message the agent was sent, in order.
    pub(super) fn messages(&self) -> Vec<Value> {
        recorded(&self.transcript)
            .iter()
            .map(|line| serde_json::from_str(line).expect("the host writes JSON"))
            .collect()
    }

    /// The next action the client is sent.
    pub(super) async fn next_action(&mut self) -> Value {
        loop {
            let message = self.receive().await;
            if message["method"] == "action" {
                return message["params"]["action"].clone();
            }
        }
    }
}

pub(super) fn agent_with_settings() -> Value {
    json!({
        "session": {
            "modes": {"currentModeId": "ask", "availableModes": [
                {"id": "ask", "name": "Ask"}, {"id": "code", "name": "Code"},
                {"id": "locked", "name": "Locked"},
            ]},
            "configOptions": [
                {"id": "model", "name": "Model", "type": "select", "currentValue": "small",
                    "options": [{"value": "small", "name": "Small"}, {"value": "large", "name": "Large"},
                        {"value": "largest", "name": "Largest"}]},
                {"id": "fast", "name": "Fast", "type": "boolean", "currentValue": false},
            ],
        },
        "refuse_modes": ["locked"],
        "settles_on": {"large": "largest"},
        "prompt_notifications": [
            {"method": "session/update", "params": {"update": {
                "sessionUpdate": "tool_call", "toolCallId": "c1", "title": "Look around", "status": "completed",
            }}},
            {"method": "session/update", "params": {"update": {
                "sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": "All done."},
            }}},
        ],
    })
}

/// ACP-V1-SCHEMA-SET-MODE-SHAPE, ACP-V1-MODES-SET-MODE-ID-LISTED: a mode a
/// client picks reaches the agent, and one the agent does not list never does.
#[tokio::test]
async fn sets_only_a_mode_the_agent_lists() {
    let mut agent = CustomAgent::start(agent_with_settings()).await;
    assert_eq!(agent.setting("mode"), Some(json!("ask")));
    let refused = agent.set(json!({"mode": "yolo"})).await;
    assert!(refused.is_some(), "an unlisted mode is rejected");
    assert_eq!(agent.set(json!({"mode": "code"})).await, None);
    eventually(|| !agent.sent("session/set_mode").is_empty()).await;
    assert_eq!(
        agent.sent("session/set_mode"),
        [json!({"sessionId": "s-1", "modeId": "code"})]
    );
    assert_eq!(agent.setting("mode"), Some(json!("code")));
    // The agent has the last word: a mode it refuses goes back.
    assert_eq!(agent.set(json!({"mode": "locked"})).await, None);
    eventually(|| agent.sent("session/set_mode").len() == 2).await;
    let dispatcher = agent.dispatcher.clone();
    eventually(|| CustomAgent::setting_of(&dispatcher, "mode") == Some(json!("code"))).await;
    agent.runtime.shutdown().await;
}

/// ACP-V1-SCHEMA-SET-CONFIG-OPTION-SHAPE, ACP-V1-CONFIG-SET-VALUE-VALID: an
/// option is set to a value it lists, or to a boolean when it is one, and to
/// nothing else.
#[tokio::test]
async fn sets_only_a_value_the_option_takes() {
    let mut agent = CustomAgent::start(agent_with_settings()).await;
    assert_eq!(agent.setting("model"), Some(json!("small")));
    for wrong in [
        json!({"model": "huge"}),
        json!({"model": true}),
        json!({"fast": "yes"}),
        json!({"fast": 1}),
    ] {
        let refused = agent.set(wrong.clone()).await;
        assert!(refused.is_some(), "{wrong} is rejected");
    }
    assert_eq!(agent.set(json!({"model": "large"})).await, None);
    eventually(|| agent.sent("session/set_config_option").len() == 1).await;
    assert_eq!(agent.set(json!({"fast": true})).await, None);
    eventually(|| agent.sent("session/set_config_option").len() == 2).await;
    assert_eq!(
        agent.sent("session/set_config_option"),
        [
            json!({"sessionId": "s-1", "configId": "model", "value": "large"}),
            json!({"sessionId": "s-1", "configId": "fast", "type": "boolean", "value": true}),
        ]
    );
    // It shows what the agent settled on, not what was asked for.
    let dispatcher = agent.dispatcher.clone();
    eventually(|| CustomAgent::setting_of(&dispatcher, "model") == Some(json!("largest"))).await;
    assert_eq!(agent.setting("fast"), Some(json!(true)));
    agent.runtime.shutdown().await;
}

/// A custom agent from the client's first message to its answer, through the
/// real host, store, accounts, mapper and process.
#[tokio::test]
async fn a_custom_agent_answers_an_ahp_client() {
    let mut agent = CustomAgent::start(agent_with_settings()).await;
    let chat = agent.chat.clone();
    agent.call("subscribe", json!({"channel": chat})).await;
    let started = json!({
        "type": "chat/turnStarted",
        "turnId": "t1",
        "startedAt": "2026-12-22T00:00:00Z",
        "message": {"text": "have a look", "origin": {"kind": "user"}},
    });
    assert_eq!(agent.dispatch(&chat, started).await, None);
    let dispatcher = agent.dispatcher.clone();
    let turn = || {
        let state = dispatcher.chat_state(&chat)?;
        state.active_turn.is_none().then_some(())?;
        serde_json::to_value(state.turns.first()?).ok()
    };
    eventually(|| turn().is_some()).await;
    let turn = turn().unwrap();
    assert_eq!(turn["id"], "t1");
    assert_eq!(turn["state"], "complete");
    let shown = turn["responseParts"].to_string();
    assert!(shown.contains("Look around"), "{shown}");
    assert!(shown.contains("All done."), "{shown}");
    assert_eq!(
        agent.sent("session/prompt"),
        [json!({"sessionId": "s-1", "prompt": [{"type": "text", "text": "have a look"}]})]
    );
    assert_eq!(agent.sent("session/new")[0]["cwd"], "/tmp");
    let closed = agent
        .call("disposeSession", json!({"channel": CustomAgent::SESSION}))
        .await;
    assert!(closed.get("error").is_none(), "{closed}");
    agent.runtime.shutdown().await;
}

/// An agent that dies on a message saying "crash", and can load its session.
const FRAGILE_AGENT: &str = r#"
import json, os, sys
out = open(os.environ["MOCK_ACP_TRANSCRIPT"], "a", encoding="utf-8")
for line in sys.stdin:
    out.write(json.dumps(line) + "\n")
    out.flush()
    message = json.loads(line)
    method = message.get("method")
    if "id" not in message or method is None:
        continue
    if "crash" in line:
        sys.exit(3)
    result = {}
    if method == "initialize":
        result = {"protocolVersion": 1, "agentCapabilities": {"loadSession": True}}
    elif method == "session/new":
        result = {"sessionId": "s-1"}
    elif method == "session/prompt":
        result = {"stopReason": "end_turn"}
    print(json.dumps({"jsonrpc": "2.0", "id": message["id"], "result": result}), flush=True)
"#;

/// A session whose agent died takes the next message with a new one.
#[tokio::test]
async fn a_session_runs_again_after_its_agent_crashed() {
    let mut agent = CustomAgent::start_as(FRAGILE_AGENT, json!({}), false).await;
    let chat = agent.chat.clone();
    for (index, (turn, text, state)) in [("t1", "crash", "error"), ("t2", "hello", "complete")]
        .into_iter()
        .enumerate()
    {
        let started = json!({
            "type": "chat/turnStarted", "turnId": turn, "startedAt": "2026-12-22T00:00:00Z",
            "message": {"text": text, "origin": {"kind": "user"}},
        });
        assert_eq!(agent.dispatch(&chat, started).await, None);
        let dispatcher = agent.dispatcher.clone();
        let ended = || {
            let chat = dispatcher.chat_state(&chat)?;
            chat.active_turn.is_none().then_some(())?;
            serde_json::to_value(chat.turns.get(index)?).ok()
        };
        eventually(|| ended().is_some()).await;
        let ended = ended().unwrap();
        assert_eq!(ended["state"], state, "{ended}");
    }
    assert_eq!(agent.sent("session/load")[0]["sessionId"], "s-1");
    agent.runtime.shutdown().await;
}

/// An agent whose options change by themselves right after each change it
/// takes, in the same write as its answer.
const RESTLESS_AGENT: &str = r#"
import json, sys, time
def options(value):
    return [{"id": "level", "name": "Level", "type": "select", "currentValue": value,
        "options": [{"value": v, "name": v} for v in ("low", "high", "auto")]}]
for line in sys.stdin:
    message = json.loads(line)
    method = message.get("method")
    if "id" not in message or method is None:
        continue
    result, after = {}, ""
    if method == "initialize":
        result = {"protocolVersion": 1, "agentCapabilities": {}}
    elif method == "session/new":
        result = {"sessionId": "s-1", "configOptions": options("low")}
    elif method == "session/set_config_option":
        time.sleep(message["params"].get("wait", 0))
        result = {"configOptions": options(message["params"]["value"])}
        after = json.dumps({"jsonrpc": "2.0", "method": "session/update", "params": {"sessionId": "s-1",
            "update": {"sessionUpdate": "config_option_update", "configOptions": options("auto")}}}) + "\n"
    answer = json.dumps({"jsonrpc": "2.0", "id": message["id"], "result": result}) + "\n"
    sys.stdout.write(answer + after)
    sys.stdout.flush()
"#;

#[tokio::test]
async fn an_update_sent_right_after_an_answer_is_the_newer_one() {
    let mut agent = CustomAgent::start_as(RESTLESS_AGENT, json!({}), false).await;
    assert_eq!(agent.set(json!({"level": "high"})).await, None);
    let dispatcher = agent.dispatcher.clone();
    let level = || {
        let config = dispatcher.session_state(CustomAgent::SESSION)?.config?;
        config.values.get("level").cloned()
    };
    // Both have arrived once the agent's own change was kept or undone.
    eventually(|| level() != Some(json!("high"))).await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(level(), Some(json!("auto")));
    agent.runtime.shutdown().await;
}

/// An answer nobody waits for any more holds up nothing the agent sends next.
#[tokio::test]
async fn an_answer_whose_asker_is_gone_does_not_stop_the_reader() {
    let agent = CustomAgent::start_as(RESTLESS_AGENT, json!({}), false).await;
    let session = SessionId::new(CustomAgent::SESSION.trim_start_matches("ahp-session:/"));
    let params = json!({"configId": "level", "value": "high", "wait": 0.3});
    let asked = agent
        .runtime
        .request(&session, "session/set_config_option", params);
    assert!(
        tokio::time::timeout(Duration::from_millis(100), asked)
            .await
            .is_err()
    );
    let dispatcher = agent.dispatcher.clone();
    eventually(|| {
        dispatcher
            .session_state(CustomAgent::SESSION)
            .and_then(|state| state.config)
            .is_some_and(|config| config.values.get("level") == Some(&json!("auto")))
    })
    .await;
    agent.runtime.shutdown().await;
}

/// A client of a new host over `store`, with session folders under `dir`. A
/// `store` used before is a Labby restart.
pub(super) async fn connect_over(
    dir: &std::path::Path,
    store: SqliteSessionStore,
    custom: BTreeMap<String, LaunchSpec>,
    offered: &str,
) -> CustomAgent {
    let config = ProviderConfig {
        custom,
        shutdown_grace: Duration::from_millis(500),
        ..ProviderConfig::default()
    };
    let accounts = Accounts::memory(dir.join("codex"), Arc::new(NoSecrets)).unwrap();
    connect_with(dir, store, config, accounts, offered).await
}

pub(super) async fn connect_with(
    dir: &std::path::Path,
    store: SqliteSessionStore,
    config: ProviderConfig,
    accounts: Accounts,
    offered: &str,
) -> CustomAgent {
    let (sink, events) = mpsc::channel(64);
    let runtime = AcpProviderRuntime::new(config, sink.clone()).with_accounts(accounts.clone());
    let runtime = Arc::new(runtime);
    let host = Host::with_agents(
        Limits::default(),
        agent_info(ProviderKind::from_name(offered).unwrap(), offered, "")
            .into_iter()
            .collect(),
        store,
        Arc::clone(&runtime),
        accounts.clone(),
        AcpMapper::new(sink),
    );
    host.set_session_workspaces(dir.join("workspaces"));
    drop(host.run_provider_events(events));
    let mut agent = CustomAgent {
        conn: host.connect(OwnerId::new("jake")),
        transcript: dir.join("transcript.jsonl"),
        runtime,
        accounts,
        dispatcher: host.dispatcher(),
        chat: String::new(),
        next_id: 0,
        _dir: tempfile::tempdir().unwrap(),
    };
    let root = agent
        .call(
            "initialize",
            json!({"channel": "ahp-root://", "protocolVersions": ["1.1.0"], "clientId": "c1",
                "initialSubscriptions": ["ahp-root://"]}),
        )
        .await;
    assert!(
        root.to_string()
            .contains(&format!("\"provider\":\"{offered}\"")),
        "the client is offered the agent: {root}"
    );
    agent
}

/// Subscribe to the session and its chat; returns the session's state.
pub(super) async fn open_chat(agent: &mut CustomAgent) -> Value {
    let snapshot = agent
        .call("subscribe", json!({"channel": CustomAgent::SESSION}))
        .await;
    let state = snapshot["result"]["snapshot"]["state"].clone();
    state["defaultChat"]
        .as_str()
        .expect("a default chat")
        .clone_into(&mut agent.chat);
    let chat = agent.chat.clone();
    agent.call("subscribe", json!({"channel": chat})).await;
    state
}

/// Create a session that names no folder, and wait until it is ready.
pub(super) async fn create_folderless(agent: &mut CustomAgent, meta: Value) {
    let created = agent
        .call(
            "createSession",
            json!({"channel": CustomAgent::SESSION, "provider": "helper", "_meta": meta}),
        )
        .await;
    assert!(created.get("error").is_none(), "{created}");
    let dispatcher = agent.dispatcher.clone();
    eventually(|| {
        dispatcher
            .session_state(CustomAgent::SESSION)
            .is_some_and(|state| state.lifecycle == SessionLifecycle::Ready)
    })
    .await;
}

/// After a restart, only the agent has a session's messages. A client that
/// opens the chat sees them without sending one, and the agent does not stay.
#[tokio::test]
async fn opening_a_stored_chat_shows_its_messages_and_lets_the_agent_go() {
    let dir = tempfile::tempdir().unwrap();
    let said = |kind: &str, text: &str| json!({"sessionUpdate": kind, "content": {"type": "text", "text": text}});
    let profile = json!({
        "initialize": {"protocolVersion": 1, "agentCapabilities":
            {"loadSession": true, "sessionCapabilities": {"close": {}}}},
        "on": {"session/load": {"result": {}, "updates": [
            said("user_message_chunk", "what is up"),
            said("agent_message_chunk", "the sky"),
            {"sessionUpdate": "session_info_update", "title": "Sky talk"},
        ]}},
    });
    let (spec, transcript) = mock_agent(dir.path(), &profile);
    let custom = BTreeMap::from([("helper".to_owned(), spec)]);
    let store = SqliteSessionStore::memory().unwrap();
    let mut agent = connect_over(dir.path(), store.clone(), custom.clone(), "helper").await;
    create_folderless(&mut agent, json!({})).await;
    agent.runtime.shutdown().await;

    let mut agent = connect_over(dir.path(), store.clone(), custom, "helper").await;
    let before = listed(&mut agent).await;
    let stored = rows(&store).await;
    // Until then a client can tell it from a chat without messages.
    let state = open_chat(&mut agent).await;
    assert_eq!(state["_meta"]["historyUnread"], true);
    let (dispatcher, chat) = (agent.dispatcher.clone(), agent.chat.clone());
    let unread = || is_unread(&dispatcher);
    let turns = || dispatcher.chat_state(&chat).unwrap().turns;
    eventually(|| !turns().is_empty()).await;
    let shown = serde_json::to_string(&turns()).unwrap();
    assert!(
        shown.contains("what is up") && shown.contains("the sky"),
        "{shown}"
    );
    eventually(|| !unread()).await;
    let asked = |method: &str| {
        let method = format!("\"{method}\"");
        recorded(&transcript)
            .iter()
            .filter(|line| line.contains(&method))
            .count()
    };
    eventually(|| asked("session/close") == 1).await;
    assert_eq!((asked("session/load"), asked("session/prompt")), (1, 0));

    // The title is news, but looking at a chat is no change to it.
    let after = listed(&mut agent).await;
    assert_eq!(after["title"], "Sky talk");
    assert_eq!(after["modifiedAt"], before["modifiedAt"]);
    let mut now = rows(&store).await;
    for _ in 0..200 {
        if now[0].title.is_some() {
            break;
        }
        // The index hears of the title behind the read.
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        now = rows(&store).await;
    }
    assert_eq!(now[0].title.as_deref(), Some("Sky talk"));
    assert_eq!(now[0].updated_at, stored[0].updated_at);

    // A message goes on from there, and shows the earlier ones once.
    let started = json!({
        "type": "chat/turnStarted", "turnId": "t1", "startedAt": "2026-12-22T00:00:00Z",
        "message": {"text": "hi", "origin": {"kind": "user"}},
    });
    assert_eq!(agent.dispatch(&chat, started).await, None);
    eventually(|| turns().last().is_some_and(|turn| turn.id == "t1")).await;
    assert_eq!(turns().len(), 2);
    assert_eq!((asked("session/load"), asked("session/prompt")), (2, 1));
    agent.runtime.shutdown().await;
}

/// A chat in its agent's archive shows its messages all the same.
#[tokio::test]
async fn opening_a_chat_the_agent_does_not_open_shows_its_messages() {
    let dir = tempfile::tempdir().unwrap();
    let store = SqliteSessionStore::memory().unwrap();
    let initialize = json!({"protocolVersion": 1, "agentCapabilities": {"loadSession": true},
        "_meta": {"sessionRead": {"supported": true}}});
    let (spec, _) = mock_agent(dir.path(), &json!({"initialize": initialize}));
    let custom = BTreeMap::from([("helper".to_owned(), spec)]);
    let mut agent = connect_over(dir.path(), store.clone(), custom, "helper").await;
    create_folderless(&mut agent, json!({})).await;
    agent.runtime.shutdown().await;

    let said = |kind: &str, text: &str| json!({"sessionUpdate": kind, "content": {"type": "text", "text": text}});
    let profile = json!({"initialize": initialize, "on": {
        "session/load": {"error": {"code": -32002, "message": "Session not found"}},
        "_session/read": {"result": {}, "updates": [
            said("user_message_chunk", "what is up"),
            said("agent_message_chunk", "the sky"),
        ]},
    }});
    let (spec, transcript) = mock_agent(dir.path(), &profile);
    let custom = BTreeMap::from([("helper".to_owned(), spec)]);
    let mut agent = connect_over(dir.path(), store, custom, "helper").await;
    open_chat(&mut agent).await;
    let (dispatcher, chat) = (agent.dispatcher.clone(), agent.chat.clone());
    let turns = || dispatcher.chat_state(&chat).unwrap().turns;
    eventually(|| !turns().is_empty()).await;
    let shown = serde_json::to_string(&turns()).unwrap();
    assert!(
        shown.contains("what is up") && shown.contains("the sky"),
        "{shown}"
    );
    // Once: what was read stays.
    agent.call("subscribe", json!({"channel": chat})).await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    let lines = recorded(&transcript);
    let reads = lines.iter().filter(|line| line.contains("_session/read\""));
    assert_eq!(reads.count(), 1);
    agent.runtime.shutdown().await;
}

/// Codex can answer that a chat it has not opened yet has no messages. That is
/// not taken for its history, and the first message brings what there is.
#[tokio::test]
async fn a_chat_that_reads_as_empty_is_not_taken_for_an_empty_one() {
    let dir = tempfile::tempdir().unwrap();
    let store = SqliteSessionStore::memory().unwrap();
    let initialize = json!({"protocolVersion": 1, "agentCapabilities": {"loadSession": true},
        "_meta": {"sessionRead": {"supported": true}}});
    let said = |kind: &str, text: &str| json!({"sessionUpdate": kind, "content": {"type": "text", "text": text}});
    let profile = json!({"initialize": initialize, "on": {
        "_session/read": {"result": {}},
        "session/load": {"result": {}, "updates": [
            said("user_message_chunk", "what is up"),
            said("agent_message_chunk", "the sky"),
        ]},
    }});
    let (spec, transcript) = mock_agent(dir.path(), &profile);
    let custom = BTreeMap::from([("helper".to_owned(), spec)]);
    let mut agent = connect_over(dir.path(), store.clone(), custom.clone(), "helper").await;
    create_folderless(&mut agent, json!({})).await;
    agent.runtime.shutdown().await;
    let id = rows(&store).await[0].id.clone();
    let extras = crate::SessionExtras {
        unopened: true,
        ..crate::SessionExtras::default()
    };
    let store = store.with_sealer(Arc::new(FlakySealer(Arc::default())));
    store.put_extras(&id, &extras).await.unwrap();

    let mut agent = connect_over(dir.path(), store, custom, "helper").await;
    open_chat(&mut agent).await;
    let dispatcher = agent.dispatcher.clone();
    let why = || {
        let state = dispatcher.session_state(CustomAgent::SESSION).unwrap();
        serde_json::to_string(&state.meta).unwrap()
    };
    eventually(|| why().contains("no earlier messages")).await;
    assert!(is_unread(&agent.dispatcher), "{}", why());
    let loads = || {
        recorded(&transcript)
            .iter()
            .filter(|l| l.contains("\"session/load\""))
            .count()
    };
    assert_eq!(loads(), 0);

    let shown = one_turn(&mut agent).await;
    assert!(shown.contains("what is up"), "{shown}");
    assert!(!is_unread(&agent.dispatcher));
    agent.runtime.shutdown().await;
}

/// Reading a chat can tell less than it has, as Codex does of a file that has
/// grown since it last looked. The first message shows all of it, and what was
/// sent here stays.
#[tokio::test]
async fn the_first_message_shows_what_reading_left_out() {
    let dir = tempfile::tempdir().unwrap();
    let store = SqliteSessionStore::memory().unwrap();
    let initialize = json!({"protocolVersion": 1, "agentCapabilities": {"loadSession": true},
        "_meta": {"sessionRead": {"supported": true}}});
    let said = |kind: &str, text: &str| json!({"sessionUpdate": kind, "content": {"type": "text", "text": text}});
    let older = [
        said("user_message_chunk", "older"),
        said("agent_message_chunk", "reply"),
    ];
    let newer = [
        said("user_message_chunk", "what is up"),
        said("agent_message_chunk", "the sky"),
    ];
    let all = [older.clone(), newer].concat();
    let profile = json!({"initialize": initialize, "on": {
        "_session/read": {"result": {}, "updates": older},
        "session/load": {"result": {}, "updates": all},
    }});
    let (spec, transcript) = mock_agent(dir.path(), &profile);
    let custom = BTreeMap::from([("helper".to_owned(), spec)]);
    let mut agent = connect_over(dir.path(), store.clone(), custom.clone(), "helper").await;
    create_folderless(&mut agent, json!({})).await;
    agent.runtime.shutdown().await;
    let id = rows(&store).await[0].id.clone();
    let extras = crate::SessionExtras {
        unopened: true,
        ..crate::SessionExtras::default()
    };
    let store = store.with_sealer(Arc::new(FlakySealer(Arc::default())));
    store.put_extras(&id, &extras).await.unwrap();

    let mut agent = connect_over(dir.path(), store, custom, "helper").await;
    open_chat(&mut agent).await;
    let (dispatcher, chat) = (agent.dispatcher.clone(), agent.chat.clone());
    let asked = || {
        let state = dispatcher.chat_state(&chat).unwrap();
        let turns = state.turns.into_iter();
        turns.map(|turn| turn.message.text).collect::<Vec<_>>()
    };
    eventually(|| !asked().is_empty()).await;
    assert_eq!(asked(), ["older"]);
    let lines = recorded(&transcript);
    assert!(!lines.iter().any(|line| line.contains("\"session/load\"")));

    one_turn(&mut agent).await;
    eventually(|| asked().last().is_some_and(|last| last == "hi")).await;
    assert_eq!(asked(), ["older", "what is up", "hi"]);
    let shown = serde_json::to_string(&dispatcher.chat_state(&chat).unwrap()).unwrap();
    assert!(shown.contains("the sky"), "{shown}");
    agent.runtime.shutdown().await;
}

/// Whether the one session says that its chat lacks messages.
fn is_unread(dispatcher: &crate::host::Dispatcher) -> bool {
    let state = dispatcher.session_state(CustomAgent::SESSION).unwrap();
    state
        .meta
        .is_some_and(|meta| meta.contains_key("historyUnread"))
}

/// A chat that cannot be read and whose message fails still says that it lacks
/// messages: the failed turn is not all of it. A chat without any does not.
#[tokio::test]
async fn a_chat_that_cannot_be_read_goes_on_saying_so() {
    let dir = tempfile::tempdir().unwrap();
    let store = SqliteSessionStore::memory().unwrap();
    let initialize = json!({"protocolVersion": 1, "agentCapabilities": {"loadSession": true}});
    let (spec, _) = mock_agent(dir.path(), &json!({"initialize": initialize}));
    let custom = BTreeMap::from([("helper".to_owned(), spec)]);
    let mut agent = connect_over(dir.path(), store.clone(), custom, "helper").await;
    create_folderless(&mut agent, json!({})).await;
    open_chat(&mut agent).await;
    assert!(!is_unread(&agent.dispatcher));
    one_turn(&mut agent).await;
    assert!(!is_unread(&agent.dispatcher));
    agent.runtime.shutdown().await;

    let profile = json!({"initialize": initialize, "on": {
        "session/load": {"error": {"code": -32000, "message": "not now"}}}});
    let (spec, _) = mock_agent(dir.path(), &profile);
    let custom = BTreeMap::from([("helper".to_owned(), spec)]);
    let mut agent = connect_over(dir.path(), store, custom, "helper").await;
    open_chat(&mut agent).await;
    let failed = one_turn(&mut agent).await;
    assert!(failed.contains("not now"), "{failed}");
    assert!(is_unread(&agent.dispatcher));
    agent.runtime.shutdown().await;
}

/// The index rows of the one owner.
async fn rows(store: &SqliteSessionStore) -> Vec<crate::SessionRecord> {
    store.list_sessions(&OwnerId::new("jake")).await.unwrap()
}

/// The one session as the host lists it.
async fn listed(agent: &mut CustomAgent) -> Value {
    let list = agent
        .call("listSessions", json!({"channel": "ahp-root://"}))
        .await;
    list["result"]["items"][0].clone()
}

/// Send one message and return its ended turn, as JSON text.
async fn one_turn(agent: &mut CustomAgent) -> String {
    let chat = agent.chat.clone();
    let started = json!({
        "type": "chat/turnStarted", "turnId": "t1", "startedAt": "2026-12-22T00:00:00Z",
        "message": {"text": "hi", "origin": {"kind": "user"}},
    });
    assert_eq!(agent.dispatch(&chat, started).await, None);
    let dispatcher = agent.dispatcher.clone();
    let ended = || {
        let chat = dispatcher.chat_state(&chat)?;
        chat.active_turn.is_none().then_some(())?;
        serde_json::to_string(chat.turns.first()?).ok()
    };
    eventually(|| ended().is_some()).await;
    ended().unwrap()
}

fn start_for(session: &str, owner: &str, provider: ProviderKind) -> StartSession {
    StartSession {
        session_id: SessionId::new(session),
        owner: OwnerId::new(owner),
        provider,
        account: AccountLaunch {
            account_id: AccountId::new("helper:own-login"),
            env: BTreeMap::new(),
        },
        cwd: PathBuf::from("/tmp"),
        additional_directories: Vec::new(),
        mcp_servers: vec![],
        resume: None,
        fork: None,
        extras: crate::SessionExtras::default(),
    }
}

fn custom_runtime(
    dir: &std::path::Path,
    script: &str,
) -> (Arc<AcpProviderRuntime>, mpsc::Receiver<ProviderEvent>) {
    let (spec, _) = scripted_agent(dir, script, &json!({}));
    let config = ProviderConfig {
        custom: BTreeMap::from([("helper".to_owned(), spec)]),
        shutdown_grace: Duration::from_millis(500),
        ..ProviderConfig::default()
    };
    let (sink, events) = mpsc::channel(64);
    (Arc::new(AcpProviderRuntime::new(config, sink)), events)
}

/// The configured environment cannot put another login in the place of the
/// machine's, and an agent whose start failed gets time to finish what it was
/// writing, such as a login it just refreshed.
#[tokio::test]
async fn an_agent_on_the_machines_login_uses_that_one_and_is_not_cut_off() {
    const SLOW_TO_LEAVE: &str = r#"
import json, os, sys, time
out = os.environ["OUT"]
json.dump(dict(os.environ), open(out + "/env", "w"))
for line in sys.stdin:
    m = json.loads(line)
    if m.get("method") == "initialize": answer = {"result": {"protocolVersion": 1, "agentCapabilities": {}}}
    else: answer = {"error": {"code": -32000, "message": "not now"}}
    if "id" in m: print(json.dumps({"jsonrpc": "2.0", "id": m["id"], **answer}), flush=True)
time.sleep(0.2)
open(out + "/finished", "w").close()
"#;
    let dir = tempfile::tempdir().unwrap();
    let (mut spec, _) = scripted_agent(dir.path(), SLOW_TO_LEAVE, &json!({}));
    let out = dir.path().to_string_lossy().into_owned();
    spec.env.insert("OUT".into(), out);
    for name in ["HOME", "CLAUDE_CONFIG_DIR", "ANTHROPIC_AUTH_TOKEN"] {
        spec.env.insert(name.into(), "/not-the-machines".into());
    }
    let config = ProviderConfig {
        claude: spec,
        shutdown_grace: Duration::from_secs(5),
        ..ProviderConfig::default()
    };
    let (sink, _events) = mpsc::channel(64);
    let runtime = AcpProviderRuntime::new(config, sink);
    let mut request = start_for("s", "jake", ProviderKind::Claude);
    request.account.account_id = AccountId::new("machine-1");
    assert!(runtime.start(request).await.is_err());

    eventually(|| dir.path().join("finished").exists()).await;
    let env = std::fs::read(dir.path().join("env")).unwrap();
    let env: BTreeMap<String, String> = serde_json::from_slice(&env).unwrap();
    assert!(env.values().all(|value| value != "/not-the-machines"));
    assert_eq!(env.get("HOME"), std::env::var("HOME").ok().as_ref());
}

/// An agent that gives a second session the id of an open one is refused it,
/// so no owner's output reaches another, and the first session goes on.
#[tokio::test]
async fn an_agent_session_id_given_out_twice_is_refused() {
    const SAME_ID: &str = r#"
import json, sys
def send(m): print(json.dumps({"jsonrpc": "2.0", **m}), flush=True)
for line in sys.stdin:
    m = json.loads(line); method = m.get("method")
    if "id" not in m: continue
    result = {}
    if method == "initialize": result = {"protocolVersion": 1, "agentCapabilities": {}}
    elif method == "session/new": result = {"sessionId": "main"}
    elif method == "session/prompt":
        send({"method": "session/update", "params": {"sessionId": "main", "update": {"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": "the answer"}}}})
        result = {"stopReason": "end_turn"}
    send({"id": m["id"], "result": result})
"#;
    let dir = tempfile::tempdir().unwrap();
    let (runtime, mut events) = custom_runtime(dir.path(), SAME_ID);
    let helper = ProviderKind::from_name("helper").unwrap();
    runtime
        .start(start_for("alice-1", "alice", helper))
        .await
        .unwrap();
    let second = runtime.start(start_for("bob-1", "bob", helper)).await;
    assert!(
        matches!(second, Err(AgentHostError::Conflict(_))),
        "{second:?}"
    );
    runtime
        .request(
            &SessionId::new("alice-1"),
            "session/prompt",
            json!({"prompt": []}),
        )
        .await
        .unwrap();
    let mut answered = Vec::new();
    while let Ok(event) = events.try_recv() {
        if let ProviderEvent::Notification {
            session_id, params, ..
        } = event
            && params.to_string().contains("the answer")
        {
            answered.push(session_id);
        }
    }
    runtime.shutdown().await;
    assert_eq!(answered, [SessionId::new("alice-1")]);
}

/// What an agent logs while it opens another owner's session goes to nobody.
#[tokio::test]
async fn output_while_another_owners_session_opens_is_not_forwarded() {
    const LOUD: &str = r#"
import json, sys, time
n = 0
for line in sys.stdin:
    m = json.loads(line); method = m.get("method")
    if "id" not in m: continue
    result = {}
    if method == "initialize": result = {"protocolVersion": 1, "agentCapabilities": {}}
    elif method == "session/new":
        n += 1
        print("opening folder " + m["params"]["cwd"], file=sys.stderr, flush=True)
        time.sleep(0.3)
        result = {"sessionId": f"s-{n}"}
    print(json.dumps({"jsonrpc": "2.0", "id": m["id"], "result": result}), flush=True)
"#;
    let dir = tempfile::tempdir().unwrap();
    let (runtime, mut events) = custom_runtime(dir.path(), LOUD);
    let helper = ProviderKind::from_name("helper").unwrap();
    runtime
        .start(start_for("alice-1", "alice", helper))
        .await
        .unwrap();
    let mut bob = start_for("bob-1", "bob", helper);
    bob.cwd = PathBuf::from("/bob-project");
    runtime.start(bob).await.unwrap();
    let mut leaked = Vec::new();
    while let Ok(event) = events.try_recv() {
        if let ProviderEvent::Notification {
            session_id, params, ..
        } = event
            && params.to_string().contains("bob-project")
        {
            leaked.push((session_id, params));
        }
    }
    runtime.shutdown().await;
    assert!(leaked.is_empty(), "{leaked:?}");
}

/// A session whose agent left the configuration is still there: a message says
/// why it cannot run, its folder is kept, and it can be disposed.
#[tokio::test]
async fn a_session_of_a_removed_agent_says_why_it_cannot_run() {
    let dir = tempfile::tempdir().unwrap();
    let store = SqliteSessionStore::memory().unwrap();
    let (spec, _) = mock_agent(dir.path(), &json!({}));
    let custom = BTreeMap::from([("helper".to_owned(), spec)]);
    let mut first = connect_over(dir.path(), store.clone(), custom, "helper").await;
    create_folderless(&mut first, json!({})).await;
    first.runtime.shutdown().await;
    // "e2e" in hex.
    let folder = dir.path().join("workspaces").join("653265");
    std::fs::write(folder.join("notes.txt"), "work").unwrap();

    let mut again = connect_over(dir.path(), store, BTreeMap::new(), "claude").await;
    open_chat(&mut again).await;
    let shown = one_turn(&mut again).await;
    assert!(
        shown.contains("provider helper is not configured"),
        "{shown}"
    );
    assert!(folder.join("notes.txt").exists());
    let disposed = again
        .call("disposeSession", json!({"channel": CustomAgent::SESSION}))
        .await;
    assert!(disposed.get("error").is_none(), "{disposed}");
    eventually(|| !folder.exists()).await;
}

/// Opens nothing while its flag is set, as with the wrong key.
pub(super) struct FlakySealer(pub(super) Arc<AtomicBool>);

impl SecretSealer for FlakySealer {
    fn seal(&self, _: &[u8], secret: &[u8]) -> Result<Vec<u8>> {
        Ok(secret.to_vec())
    }
    fn open(&self, _: &[u8], sealed: &[u8]) -> Result<SecretValue> {
        if self.0.load(Ordering::SeqCst) {
            return Err(AgentHostError::Forbidden);
        }
        Ok(SecretValue::new(
            String::from_utf8(sealed.to_vec()).unwrap(),
        ))
    }
}

/// Extras that could not be read back stay stored as they were, whatever is
/// set meanwhile, and the client is told its settings are missing too.
#[tokio::test]
async fn extras_that_could_not_be_read_are_not_written_over() {
    let dir = tempfile::tempdir().unwrap();
    let broken = Arc::new(AtomicBool::new(false));
    let store = SqliteSessionStore::memory()
        .unwrap()
        .with_sealer(Arc::new(FlakySealer(broken.clone())));
    let mut profile = agent_with_settings();
    profile["initialize"] =
        json!({"protocolVersion": 1, "agentCapabilities": {"loadSession": true}});
    // Its settings come with a loaded session too.
    let script = MOCK_AGENT.replace(
        "elif method in (\"session/load\", ",
        "elif method == \"session/load\":\n        ok(request_id, session)\n    elif method in (",
    );
    let (spec, _) = scripted_agent(dir.path(), &script, &profile);
    let custom = BTreeMap::from([("helper".to_owned(), spec)]);
    let mut first = connect_over(dir.path(), store.clone(), custom.clone(), "helper").await;
    let browser = json!({"name": "browser", "command": "b", "args": [], "env": []});
    create_folderless(&mut first, json!({"acp": {"mcpServers": [browser]}})).await;
    assert_eq!(first.set(json!({"mode": "code"})).await, None);
    let id = SessionId::new("e2e");
    let mut before = crate::SessionExtras::default();
    for _ in 0..100 {
        before = store.get_extras(&id).await.unwrap();
        if !before.settings.is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(before.settings.get("mode"), Some(&json!("code")));
    assert_eq!(before.mcp_servers.len(), 1);
    first.runtime.shutdown().await;

    broken.store(true, Ordering::SeqCst);
    let mut again = connect_over(dir.path(), store.clone(), custom, "helper").await;
    broken.store(false, Ordering::SeqCst);
    let snapshot = open_chat(&mut again).await;
    let notice = snapshot["_meta"]["acp"]["error"].as_str().unwrap();
    assert!(notice.contains("settings, such as its mode"), "{notice}");
    one_turn(&mut again).await;
    assert_eq!(again.setting("mode"), Some(json!("ask")));
    assert_eq!(again.set(json!({"model": "largest"})).await, None);
    // The change works in this run, and is kept for the agent's next start.
    let dispatcher = again.dispatcher.clone();
    eventually(|| {
        dispatcher.kept_settings(CustomAgent::SESSION).get("model") == Some(&json!("largest"))
    })
    .await;
    // Time for a write to the store, had one been queued.
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(store.get_extras(&id).await.unwrap(), before);
    again.runtime.shutdown().await;
}

/// An agent whose model setting is `llm`, in a session with no message yet,
/// after a restart of the host, and what the host stored. It answers
/// `session/load` as `load` says, and with an error also `session/status`.
async fn restarted_before_the_first_message(
    load: Value,
) -> (tempfile::TempDir, CustomAgent, SqliteSessionStore) {
    let dir = tempfile::tempdir().unwrap();
    let mut profile = json!({
        "initialize": {"protocolVersion": 1, "agentCapabilities": {"loadSession": true}},
        "session": {"configOptions": [{"id": "llm", "category": "model", "name": "Model",
            "type": "select", "currentValue": "small", "options": [
                {"value": "small", "name": "Small"}, {"value": "large", "name": "Large"}]}]},
        "prompt_notifications": [{"method": "session/update", "params": {"update": {
            "sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": "All done."}}}}],
    });
    if load.get("error").is_some() {
        let status = json!({"status": {}});
        profile["initialize"]["agentCapabilities"]["sessionCapabilities"] = status;
        profile["on"]["session/status"] = load.clone();
    }
    if !load.is_null() {
        profile["on"]["session/load"] = load;
    }
    // It lists its settings again when it opens the session.
    let script = MOCK_AGENT.replace(
        "elif method in (\"session/load\", ",
        "elif method == \"session/load\" and os.path.exists(os.environ[\"MOCK_ACP_TRANSCRIPT\"] + \".busy\"):
        send({\"jsonrpc\": \"2.0\", \"id\": request_id, \"error\": {\"code\": -32000, \"message\": \"not now\"}})
    elif method == \"session/load\":\n        ok(request_id, session)\n    elif method in (",
    );
    let (spec, _) = scripted_agent(dir.path(), &script, &profile);
    let custom = BTreeMap::from([("helper".to_owned(), spec)]);
    let store = SqliteSessionStore::memory()
        .unwrap()
        .with_sealer(Arc::new(FlakySealer(Arc::default())));
    let mut first = connect_over(dir.path(), store.clone(), custom.clone(), "helper").await;
    create_folderless(&mut first, json!({})).await;
    let id = SessionId::new("e2e");
    for _ in 0..200 {
        if store.get_extras(&id).await.unwrap().config.is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    first.runtime.shutdown().await;
    let mut again = connect_over(dir.path(), store.clone(), custom, "helper").await;
    open_chat(&mut again).await;
    (dir, again, store)
}

/// Wait until the host stored whether the session had no message yet.
async fn stored_unprompted(store: &SqliteSessionStore, unprompted: bool) {
    let id = SessionId::new("e2e");
    for _ in 0..200 {
        if store.get_extras(&id).await.unwrap().unprompted == unprompted {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(store.get_extras(&id).await.unwrap().unprompted, unprompted);
}

/// Send a message, and give the turn it ended as.
async fn said_to(agent: &mut CustomAgent, id: &str, model: Option<&str>) -> String {
    let mut message = json!({"text": "hi", "origin": {"kind": "user"}});
    if let Some(model) = model {
        message["model"] = json!({"id": model});
    }
    let turn = json!({"type": "chat/turnStarted", "turnId": id,
        "startedAt": "2026-12-25T00:00:00Z", "message": message});
    let chat = agent.chat.clone();
    assert_eq!(agent.dispatch(&chat, turn).await, None);
    let ended = || {
        let state = agent.dispatcher.chat_state(&chat).unwrap();
        let turn = state.turns.into_iter().find(|turn| turn.id == id);
        turn.filter(|_| state.active_turn.is_none())
    };
    eventually(|| ended().is_some()).await;
    serde_json::to_string(&ended()).unwrap()
}

#[tokio::test]
async fn a_session_without_a_message_starts_over_after_a_host_restart() {
    let unknown = json!({"error": {"code": -32002, "message": "Resource not found"}});
    let (_dir, mut agent, store) = restarted_before_the_first_message(unknown.clone()).await;
    for id in ["t1", "t2"] {
        let turn = said_to(&mut agent, id, None).await;
        assert!(turn.contains("All done."), "{turn}");
    }
    stored_unprompted(&store, false).await;

    let (_dir, mut agent, _) = restarted_before_the_first_message(unknown).await;
    let chat = agent.chat.clone();
    let queued = json!({"type": "chat/pendingMessageSet", "kind": "queued", "id": "q1",
        "message": {"text": "hi", "origin": {"kind": "user"}}});
    assert_eq!(agent.dispatch(&chat, queued).await, None);
    let turns = || agent.dispatcher.chat_state(&chat).unwrap().turns;
    eventually(|| turns().len() == 1).await;
    let turn = serde_json::to_string(&turns()).unwrap();
    assert!(turn.contains("All done."), "{turn}");
}

/// Works on a message "long" until it is stopped, and tells that one again when
/// it opens the session.
const LONG_AGENT: &str = r#"
import json, os, sys
def send(message):
    print(json.dumps({"jsonrpc": "2.0", **message}), flush=True)
def says(kind, text):
    send({"method": "session/update", "params": {"sessionId": "s-1",
        "update": {"sessionUpdate": kind, "content": {"type": "text", "text": text}}}})
for line in sys.stdin:
    message = json.loads(line)
    with open(os.environ["MOCK_ACP_TRANSCRIPT"], "a") as log:
        log.write(json.dumps(line.rstrip("\n")) + "\n")
    method = message.get("method")
    if "id" not in message or method is None:
        continue
    result = {}
    if method == "initialize":
        result = {"protocolVersion": 1, "agentCapabilities": {"loadSession": True}}
    elif method == "session/new":
        result = {"sessionId": "s-1"}
    elif method == "session/load":
        says("user_message_chunk", "long")
        says("agent_message_chunk", "Working")
    elif method == "session/prompt":
        text = message["params"]["prompt"][0]["text"]
        says("agent_message_chunk", "Working" if text == "long" else "All done.")
        if text == "long":
            continue
        result = {"stopReason": "end_turn"}
    send({"id": message["id"], "result": result})
"#;

/// With a real file and a real agent, as Labby finds them after it was stopped
/// or killed.
#[tokio::test]
async fn a_host_that_starts_again_has_the_cut_off_reply_and_what_waited_behind_it() {
    for killed in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let (spec, _) = scripted_agent(dir.path(), LONG_AGENT, &json!({}));
        let custom = BTreeMap::from([("helper".to_owned(), spec)]);
        let open = |name: &str| {
            let store = SqliteSessionStore::open_at(&dir.path().join(name)).unwrap();
            store.with_sealer(Arc::new(FlakySealer(Arc::default())))
        };
        let store = open("sessions.sqlite3");
        let mut first = connect_over(dir.path(), store.clone(), custom.clone(), "helper").await;
        create_folderless(&mut first, json!({})).await;
        open_chat(&mut first).await;
        let chat = first.chat.clone();
        let says = |text: &str| json!({"text": text, "origin": {"kind": "user"}});
        let long = json!({"type": "chat/turnStarted", "turnId": "t1",
            "startedAt": "2026-12-25T00:00:00Z", "message": says("long")});
        assert_eq!(first.dispatch(&chat, long).await, None);
        eventually(|| first.sent("session/prompt").len() == 1).await;
        let next = json!({"type": "chat/pendingMessageSet", "kind": "queued", "id": "q1",
            "message": says("next")});
        assert_eq!(first.dispatch(&chat, next).await, None);
        let draft = json!({"type": "chat/draftChanged", "draft": says("half a")});
        assert_eq!(first.dispatch(&chat, draft).await, None);
        if !killed {
            first.dispatcher.end_sessions().await;
        }
        let id = SessionId::new("e2e");
        for _ in 0..200 {
            if store.get_extras(&id).await.unwrap().waiting.draft.is_some() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        // The file as it is now, whatever the first host still does.
        std::fs::copy(
            dir.path().join("sessions.sqlite3"),
            dir.path().join("then.sqlite3"),
        )
        .unwrap();
        first.runtime.shutdown().await;

        let mut again = connect_over(dir.path(), open("then.sqlite3"), custom, "helper").await;
        open_chat(&mut again).await;
        assert_eq!(again.chat, chat);
        let dispatcher = again.dispatcher.clone();
        let state = || dispatcher.chat_state(&chat).unwrap();
        eventually(|| state().turns.len() == 1).await;
        let shown = serde_json::to_value(state()).unwrap();
        let turn = &shown["turns"][0];
        assert_eq!(turn["message"]["text"], "long", "{shown}");
        assert_eq!(shown["queuedMessages"][0]["message"]["text"], "next");
        assert_eq!(shown["draft"]["text"], "half a");
        assert_eq!(again.sent("session/prompt").len(), 1, "killed: {killed}");
        if !killed {
            let end = turn["responseParts"].as_array().unwrap().last().unwrap();
            assert_eq!(end["error"]["errorType"], "hostStopped", "{shown}");
            assert_eq!(end["resumable"], true);
        }

        // A client goes on, and then the queued message goes out, once.
        said_to(&mut again, "t2", None).await;
        eventually(|| state().turns.len() == 3 && state().active_turn.is_none()).await;
        let prompts = again.sent("session/prompt");
        let texts: Vec<_> = prompts.iter().map(|p| &p["prompt"][0]["text"]).collect();
        assert_eq!(texts, ["long", "hi", "next"]);
        assert!(state().queued_messages.is_none());
        again.runtime.shutdown().await;
    }
}

/// Only a message that the agent was sent makes it keep the session.
#[tokio::test]
async fn a_message_that_was_not_sent_is_not_the_first() {
    let (dir, mut agent, store) = restarted_before_the_first_message(Value::Null).await;
    let busy = dir.path().join("transcript.jsonl.busy");
    std::fs::write(&busy, "").unwrap();
    let turn = said_to(&mut agent, "t1", None).await;
    assert!(turn.contains("not now"), "{turn}");
    tokio::time::sleep(Duration::from_millis(100)).await;
    stored_unprompted(&store, true).await;
    std::fs::remove_file(&busy).unwrap();
    let chat = agent.chat.clone();
    let again = json!({"type": "chat/turnResume", "turnId": "t1"});
    assert_eq!(agent.dispatch(&chat, again).await, None);
    stored_unprompted(&store, false).await;
}

#[tokio::test]
async fn a_message_s_model_is_checked_once_the_agent_runs_after_a_host_restart() {
    for (model, says) in [
        ("small", "All done."),
        ("large", "All done."),
        ("huge", "does not offer the model"),
    ] {
        let (_dir, mut agent, _) = restarted_before_the_first_message(Value::Null).await;
        let turn = said_to(&mut agent, "t1", Some(model)).await;
        assert!(turn.contains(says), "{model}: {turn}");
        assert_eq!(turn.contains("modelChanged"), model == "huge", "{turn}");
        let set = agent.sent("session/set_config_option");
        assert_eq!(set.len(), usize::from(model == "large"), "{set:?}");
    }
}

/// Labby's own environment does not reach a custom agent.
#[tokio::test]
async fn labbys_own_environment_does_not_reach_an_agent() {
    const ENV: &str = r#"
import json, os, sys
for line in sys.stdin:
    m = json.loads(line)
    if "id" not in m: continue
    r = {"protocolVersion": 1, "agentCapabilities": {}, "_meta": {"env": sorted(os.environ)}} if m["method"] == "initialize" else {"sessionId": "s-1"}
    print(json.dumps({"jsonrpc": "2.0", "id": m["id"], "result": r}), flush=True)
"#;
    let dir = tempfile::tempdir().unwrap();
    let (runtime, _events) = custom_runtime(dir.path(), ENV);
    let helper = ProviderKind::from_name("helper").unwrap();
    runtime.start(start_for("a", "a", helper)).await.unwrap();
    let info = runtime.agent_info(&SessionId::new("a")).unwrap();
    runtime.shutdown().await;
    let names = info["_meta"]["env"].to_string();
    assert!(names.contains("MOCK_ACP_PROFILE"), "{names}");
    assert!(std::env::var_os("CARGO_MANIFEST_DIR").is_some());
    assert!(!names.contains("CARGO_MANIFEST_DIR"), "{names}");
}

/// What an agent with one open session was sent when the start of a second is
/// given up on and then answered with the session id `late`.
async fn sent_after_an_abandoned_start(late: &str) -> String {
    const LATE_ANSWER: &str = r#"
import json, os, sys
seen = open(os.path.join(os.path.dirname(os.path.abspath(__file__)), "seen"), "a")
n = 0
pending = None
for line in sys.stdin:
    m = json.loads(line); method = m.get("method")
    print(method, m.get("params", {}).get("sessionId", ""), file=seen, flush=True)
    if "id" not in m: continue
    result = {}
    if method == "initialize": result = {"protocolVersion": 1, "agentCapabilities": {"sessionCapabilities": {"close": {}}}}
    elif method == "session/new":
        n += 1
        if n == 2:
            pending = m["id"]
            continue
        result = {"sessionId": "main"}
    elif method == "session/prompt" and pending is not None:
        print(json.dumps({"jsonrpc": "2.0", "id": pending, "result": {"sessionId": "LATE"}}), flush=True)
        pending = None
    print(json.dumps({"jsonrpc": "2.0", "id": m["id"], "result": result}), flush=True)
"#;
    let dir = tempfile::tempdir().unwrap();
    let (runtime, _events) = custom_runtime(dir.path(), &LATE_ANSWER.replace("LATE", late));
    let helper = ProviderKind::from_name("helper").unwrap();
    let alice = SessionId::new("alice-1");
    runtime
        .start(start_for("alice-1", "alice", helper))
        .await
        .unwrap();
    let seen = || std::fs::read_to_string(dir.path().join("seen")).unwrap();
    // Given up on once the agent has it, however slow the host is.
    tokio::select! {
        second = runtime.start(start_for("bob-1", "bob", helper)) => panic!("{second:?}"),
        () = eventually(|| seen().matches("session/new").count() >= 2) => {}
    }
    // Two answers after the abandoned one, so a close is written before them.
    for _ in 0..2 {
        runtime
            .request(&alice, "session/prompt", json!({"prompt": []}))
            .await
            .unwrap();
    }
    let seen = seen();
    runtime.shutdown().await;
    assert_eq!(seen.matches("session/new").count(), 2, "{seen}");
    seen
}

/// That session is not the one to close.
#[tokio::test]
async fn an_abandoned_start_does_not_close_the_session_that_has_its_id() {
    let seen = sent_after_an_abandoned_start("main").await;
    assert!(!seen.contains("session/close"), "{seen}");
}

/// Nobody owns the session it made.
#[tokio::test]
async fn an_abandoned_start_closes_the_session_it_made() {
    let seen = sent_after_an_abandoned_start("late").await;
    let closes: Vec<_> = seen
        .lines()
        .filter(|l| l.contains("session/close"))
        .collect();
    assert_eq!(closes, ["session/close late"], "{seen}");
}

/// An agent repeats the sign-in it was given in its answer to `session/new`, and
/// in a field whose name only ends like an id's.
#[tokio::test]
async fn a_sign_in_is_taken_out_of_answers_and_fields_too() {
    const TOKEN: &str = "made-up-token-1";
    let dir = tempfile::tempdir().unwrap();
    let profile = json!({
        "session": {"configOptions": [{"id": "account", "name": format!("Signed in with {TOKEN}"),
            "type": "select", "currentValue": "a", "options": [{"value": "a", "name": "A"}]}]},
        "prompt_notifications": [{"method": "session/update", "params": {"update": {
            "sessionUpdate": "tool_call", "toolCallId": "t", "title": "env",
            "rawInput": {"accessKeyId": TOKEN}}}}],
    });
    let (spec, _) = scripted_agent(dir.path(), MOCK_AGENT, &profile);
    let provider = ProviderKind::from_name("helper").unwrap();
    let config = ProviderConfig {
        custom: BTreeMap::from([("helper".to_owned(), spec)]),
        ..ProviderConfig::default()
    };
    let (sink, mut events) = mpsc::channel(64);
    let runtime = AcpProviderRuntime::new(config, sink);
    let started = runtime
        .start(StartSession {
            session_id: SessionId::new("h1"),
            owner: OwnerId::new("jake"),
            provider,
            account: AccountLaunch {
                account_id: AccountId::new("a1"),
                env: BTreeMap::from([("MODEL_TOKEN".to_owned(), SecretValue::new(TOKEN))]),
            },
            cwd: PathBuf::from("/tmp"),
            additional_directories: Vec::new(),
            mcp_servers: Vec::new(),
            resume: None,
            fork: None,
            extras: crate::SessionExtras::default(),
        })
        .await
        .unwrap();
    runtime
        .request(
            &SessionId::new("h1"),
            "session/prompt",
            json!({"prompt": []}),
        )
        .await
        .unwrap();
    let mut leaks = Vec::new();
    if started.result.to_string().contains(TOKEN) {
        leaks.push("the answer to session/new");
    }
    while let Ok(event) = events.try_recv() {
        if let ProviderEvent::Notification { params, .. } = event
            && params.to_string().contains(TOKEN)
        {
            leaks.push("a tool call's input");
        }
    }
    assert!(leaks.is_empty(), "{leaks:?}");
}

/// What an adapter that lists archived chats answers to `initialize`.
fn lists_archived() -> Value {
    json!({"protocolVersion": 1, "agentCapabilities": {}, "_meta": {"jetbrains": {"air":
        {"version": 1, "capabilities": ["sessionIndex", "sessionBatchGet"]}}}})
}

/// Stored chats are read by a process that only does that and stays for the next
/// page. One that runs chats is not told of the extension.
#[tokio::test]
async fn stored_chats_have_a_process_of_their_own() {
    use crate::provider::{StoredChat, StoredChatQuery};
    let row = |id: &str, archived: bool| {
        json!({"sessionId": id, "cwd": "/work", "title": "A", "updatedAt": "2026-03-01T10:00:00Z",
            "_meta": {"jetbrains": {"air": {"archived": archived}}}})
    };
    let bare = json!({"sessionId": "c", "cwd": "/work", "updatedAt": "9000-01-01T00:00:00Z"});
    let mock = Mock::new(json!({
        "initialize": lists_archived(),
        "on": {
            "session/list": {"result": {"nextCursor": "p2",
                "sessions": [row("a", false), row("b", true), {"sessionId": "no-folder"}, {"cwd": "/no-id"}, bare]}},
            "_session/batch_get": {"result": {"sessions": [row("b", true)]}},
        },
    }));
    mock.start("h1", None).await.unwrap();
    let account = AccountLaunch {
        account_id: AccountId::new("machine-1"),
        env: BTreeMap::new(),
    };
    let ask = |query| {
        mock.runtime
            .read_stored_chats(ProviderKind::Claude, &account, query)
    };
    let page = StoredChatQuery::Page {
        cursor: Some("p1"),
        limit: 50,
    };
    let page = ask(page).await.unwrap();
    assert_eq!(page.next_cursor.as_deref(), Some("p2"));
    let chat = |id: &str, archived| StoredChat {
        status: Default::default(),
        id: id.into(),
        folder: "/work".into(),
        title: Some("A".into()),
        updated_at: Some("2026-03-01T10:00:00Z".parse().unwrap()),
        archived,
    };
    let undated = StoredChat {
        title: None,
        updated_at: None,
        ..chat("c", false)
    };
    let folderless = StoredChat {
        id: "no-folder".into(),
        folder: "".into(),
        ..undated.clone()
    };
    assert_eq!(
        page.chats,
        [chat("a", false), chat("b", true), folderless, undated]
    );
    let ids = ["b".to_owned(), "gone".to_owned()];
    let known = ask(StoredChatQuery::Ids(&ids)).await.unwrap();
    assert_eq!(known.chats, [chat("b", true)]);

    let declared: Vec<bool> = mock
        .sent("initialize")
        .iter()
        .map(|init| !init["params"]["clientCapabilities"]["_meta"]["jetbrains"].is_null())
        .collect();
    assert_eq!(declared, [false, true], "one process for both questions");
    assert_eq!(
        mock.sent("session/list")[0]["params"],
        json!({"cursor": "p1", "_meta": {"jetbrains": {"air": {"list":
            {"limit": 50, "archived": "all"}}}}})
    );
    assert_eq!(
        mock.sent("_session/batch_get")[0]["params"],
        json!({"sessionIds": ids})
    );
}

/// An adapter from before the extension would leave archived chats out without
/// a word.
#[tokio::test]
async fn an_adapter_that_cannot_list_archived_chats_is_to_be_updated() {
    use crate::provider::StoredChatQuery;
    let mock = Mock::new(capabilities(
        json!({ "sessionCapabilities": { "list": {} } }),
    ));
    let account = AccountLaunch {
        account_id: AccountId::new("machine-1"),
        env: BTreeMap::new(),
    };
    let page = StoredChatQuery::Page {
        cursor: None,
        limit: 50,
    };
    let asked = mock
        .runtime
        .read_stored_chats(ProviderKind::Codex, &account, page);
    let error = asked.await.unwrap_err().to_string();
    assert!(error.contains("update it"), "{error}");
    mock.assert_never_sent("session/list");
}

/// The history of a session that is not opened comes like one that is, and
/// leaves nothing open.
#[tokio::test]
async fn a_history_is_read_without_opening_its_session() {
    let account = AccountLaunch {
        account_id: AccountId::new("machine-1"),
        env: BTreeMap::new(),
    };
    let stored = StoredSession {
        provider: ProviderKind::Codex,
        account: &account,
        options: &Map::new(),
        id: "filed",
    };
    let (id, owner) = (SessionId::new("h1"), OwnerId::new("owner"));
    let mut mock = Mock::new(json!({
        "initialize": {"protocolVersion": 1, "agentCapabilities": {},
            "_meta": {"sessionRead": {"supported": true}}},
        "on": {"_session/read": {"result": {}, "updates": [
            {"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": "the sky"}},
        ]}},
    }));
    assert!(mock.runtime.replay(stored, &id, &owner).await.unwrap());
    let sent = mock.sent("_session/read");
    assert_eq!(sent[0]["params"], json!({"sessionId": "filed"}));
    for expected in [
        HISTORY_STARTED_METHOD,
        "session/update",
        HISTORY_LOADED_METHOD,
    ] {
        let Some(ProviderEvent::Notification {
            session_id,
            method,
            params,
            ..
        }) = mock.events.recv().await
        else {
            unreachable!("no {expected}");
        };
        assert_eq!((method.as_str(), &session_id), (expected, &id));
        assert_eq!(
            params["update"]["content"]["text"] == "the sky",
            method == "session/update"
        );
    }
    // Nothing is left that would keep the chat from being opened or read again.
    assert!(mock.runtime.replay(stored, &id, &owner).await.unwrap());
    mock.assert_never_sent("session/load");

    let old = Mock::new(capabilities(json!({})));
    assert!(!old.runtime.replay(stored, &id, &owner).await.unwrap());
    old.assert_never_sent("_session/read");
}

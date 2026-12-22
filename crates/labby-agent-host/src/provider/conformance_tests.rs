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
//! `scripts/ci/test_acp_client_conformance.py` keeps in step with this file.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::Duration;

use serde_json::{Value, json};
use tokio::sync::mpsc;

use super::*;
use crate::{OwnerId, SecretValue};

const MOCK_AGENT: &str = include_str!("mock_acp_agent.py");

struct Mock {
    runtime: Arc<AcpProviderRuntime>,
    events: mpsc::Receiver<ProviderEvent>,
    transcript: PathBuf,
    _dir: tempfile::TempDir,
}

impl Mock {
    fn new(profile: Value) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let script = dir.path().join("mock_acp_agent.py");
        std::fs::write(&script, MOCK_AGENT).unwrap();
        let transcript = dir.path().join("transcript.jsonl");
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
        let config = ProviderConfig {
            claude: spec.clone(),
            codex: spec,
            custom: Default::default(),
            initialize_timeout: Duration::from_secs(10),
            shutdown_grace: Duration::from_millis(500),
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
        std::fs::read_to_string(&self.transcript)
            .unwrap_or_default()
            .lines()
            .map(|line| serde_json::from_str::<String>(line).expect("recorded line"))
            .collect()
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
                mcp_servers: vec![McpEndpoint {
                    name: "labby-session".into(),
                    url: "http://127.0.0.1:1/mcp".into(),
                    bearer: SecretValue::new("not-a-real-token"),
                }],
                resume: resume.map(str::to_owned),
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

async fn eventually(mut check: impl FnMut() -> bool) {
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
            mcp_servers: Vec::new(),
            resume: None,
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

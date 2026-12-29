//! The agents of a Labby without OAuth: who gets a token, and where it works.

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use axum::routing::get;
use axum::{Extension, Router};
use labby_auth::auth_context::{AccessTokenId, AuthContext, AuthorizedClientId};
use labby_auth::{AuthLayer, VerifiedIdentity};
use serde_json::{Value, json};
use tower::ServiceExt as _;
use wiremock::matchers::method;
use wiremock::{Mock, ResponseTemplate};

use super::*;
use crate::api::AppState;
use crate::dispatch::agent_host::peers::tests::Fixture;
use crate::dispatch::gateway::SHARED_GATEWAY_OAUTH_SUBJECT;
use crate::dispatch::gateway::config_store::test_labby_runner_spawn;

const STATIC_TOKEN: &str = "operators-static-token";
const MCP: &str = "http://127.0.0.1:8766/mcp";

fn owner() -> OwnerId {
    OwnerId::new(STATIC_BEARER_SUBJECT)
}

fn tokens() -> Arc<AgentMcpTokens> {
    AgentMcpTokens::for_static_token(MCP.into(), &["lab:read".into(), ADMIN_SCOPE.into()])
}

fn issue(tokens: &AgentMcpTokens, session: &str, read_only: bool) -> String {
    let endpoint = tokens.issue(&owner(), &SessionId::new(session), read_only);
    endpoint.unwrap().bearer.expose().to_owned()
}

#[test]
fn the_static_tokens_agents_get_its_tools_without_admin() {
    let tokens = tokens();
    // Nobody has to connect first: this can be a chat another machine opened,
    // or an automation after a restart.
    let endpoint = tokens.issue(&owner(), &SessionId::new("s1"), false);
    let endpoint = endpoint.unwrap();
    assert_eq!(endpoint.url, MCP);
    let grant = tokens.verify(endpoint.bearer.expose()).unwrap();
    assert_eq!(grant.scopes, ["lab", "lab:read"]);
    assert_eq!(&*grant.client, AGENT_CLIENT_ID);
    assert!(tokens.is_administrators(&grant.token_id));
    assert_eq!(
        tokens.session_of(&grant.token_id),
        Some(SessionId::new("s1"))
    );
    // Its id is in logs, so it must not lead to the token.
    assert!(!endpoint.bearer.expose().contains(&*grant.token_id));
    assert!(tokens.verify(&grant.token_id).is_none());

    let reading = issue(&tokens, "s2", true);
    assert_eq!(tokens.verify(&reading).unwrap().scopes, ["lab:read"]);
}

#[test]
fn an_agent_has_no_more_than_the_static_token() {
    let reads = AgentMcpTokens::for_static_token(MCP.into(), &["lab:read".into()]);
    let grant = reads.verify(&issue(&reads, "s1", false)).unwrap();
    assert_eq!(grant.scopes, ["lab:read"]);
    assert!(!reads.is_administrators(&grant.token_id));

    let nothing = AgentMcpTokens::for_static_token(MCP.into(), &[]);
    let refused = nothing.issue(&owner(), &SessionId::new("s1"), true);
    assert!(refused.is_err());
}

#[test]
fn every_other_owner_is_refused() {
    let tokens = tokens();
    for other in [
        "",
        " static-bearer",
        "static-bearer ",
        "Static-Bearer",
        "static-bearer:primary",
        "unix-peer:uid=1000",
        "gateway",
        "principal_01",
        "person@example.com",
    ] {
        let other = OwnerId::new(other);
        // Nor does saying that they came by OAuth, which is not here, help.
        tokens.connected(&other, STATIC_BEARER_SUBJECT, true, &[ADMIN_SCOPE.into()]);
        let refused = tokens.issue(&other, &SessionId::new("s1"), false);
        let Err(why) = refused else {
            panic!("{other} got a token");
        };
        assert!(why.contains("only to agents"), "{why}");
    }
    // And nobody changed what the static token's own agents get.
    tokens.connected(&owner(), "somebody", true, &["lab:everything".into()]);
    let grant = tokens.verify(&issue(&tokens, "s2", false)).unwrap();
    assert_eq!(grant.scopes, ["lab", "lab:read"]);
}

#[test]
fn a_token_ends_with_its_agent_its_session_and_its_process() {
    let tokens = tokens();
    let first = issue(&tokens, "s1", false);
    let other = issue(&tokens, "s2", false);
    assert_ne!(first, other);
    // The adapter starts again.
    let second = issue(&tokens, "s1", false);
    assert!(tokens.verify(&first).is_none());
    assert!(tokens.verify(&second).is_some());
    tokens.revoke(&SessionId::new("s1"));
    assert!(tokens.verify(&second).is_none());
    assert!(tokens.verify(&other).is_some());
    // Labby itself starts again.
    assert!(self::tokens().verify(&other).is_none());
    for wrong in [
        String::new(),
        UNSIGNED_PREFIX.to_owned(),
        other[..other.len() - 1].to_owned(),
        format!("{other}0"),
        other.to_uppercase(),
        other.replacen(UNSIGNED_PREFIX, "", 1),
    ] {
        assert!(tokens.verify(&wrong).is_none(), "{wrong}");
    }
}

/// A signed token is only ever checked by its signature.
#[test]
fn a_signed_token_is_not_taken_for_a_random_one() {
    let tokens = tokens();
    let token = issue(&tokens, "s1", false);
    let mut state = tokens.state.lock().unwrap();
    state.live.get_mut(&SessionId::new("s1")).unwrap().hash = None;
    drop(state);
    assert!(tokens.verify(&token).is_none());
    assert!(tokens.verify("").is_none());
}

/// What a request with `token` is to the routes behind `layer`.
async fn seen_as(layer: AuthLayer, token: &str) -> Result<Value, StatusCode> {
    let show = async |auth: Extension<AuthContext>,
                      client: Option<Extension<AuthorizedClientId>>,
                      id: Option<Extension<AccessTokenId>>,
                      identity: Option<Extension<VerifiedIdentity>>| {
        axum::Json(json!({
            "sub": auth.sub, "scopes": auth.scopes, "agent": auth.is_static_token_agent(),
            "session": auth.via_session, "client": client.map(|client| client.0.0.to_string()),
            "id": id.is_some(), "identity": identity.is_some(),
        }))
    };
    let app = Router::new().route("/", get(show)).layer(layer);
    let request = Request::builder()
        .uri("/")
        .header(header::AUTHORIZATION, format!("Bearer {token}"));
    let answer = app.oneshot(request.body(Body::empty()).unwrap()).await;
    let answer = answer.unwrap();
    if answer.status() != StatusCode::OK {
        return Err(answer.status());
    }
    let body = axum::body::to_bytes(answer.into_body(), 4096).await;
    Ok(serde_json::from_slice(&body.unwrap()).unwrap())
}

#[tokio::test]
async fn an_agent_is_not_taken_for_its_owner() {
    let tokens = tokens();
    let token = issue(&tokens, "s1", false);
    let layer = |with: Option<&str>| {
        AuthLayer::new()
            .with_static_token(with.map(Into::into))
            .with_static_token_scopes(vec![ADMIN_SCOPE.into()])
            .with_agent_tokens(Some(tokens.clone()))
    };
    let seen = seen_as(layer(Some(STATIC_TOKEN)), &token).await.unwrap();
    let agent = json!({
        "sub": "static-bearer", "scopes": ["lab", "lab:read"], "agent": true,
        "session": false, "client": AGENT_CLIENT_ID, "id": true, "identity": false,
    });
    assert_eq!(seen, agent);
    let seen = seen_as(layer(Some(STATIC_TOKEN)), STATIC_TOKEN).await;
    let seen = seen.unwrap();
    assert_eq!(
        (&seen["agent"], &seen["identity"]),
        (&json!(false), &json!(true))
    );

    // It stands beside the static token, and not without it.
    let refused = Err(StatusCode::UNAUTHORIZED);
    assert_eq!(seen_as(layer(None), &token).await, refused);
    let deaf = layer(Some(STATIC_TOKEN)).with_agent_tokens(None);
    assert_eq!(seen_as(deaf, &token).await, refused);
    let picky = layer(Some(STATIC_TOKEN))
        .with_required_scopes(labby_auth::middleware::RequiredScopes::new([ADMIN_SCOPE]));
    assert_eq!(seen_as(picky, &token).await, Err(StatusCode::FORBIDDEN));
    tokens.revoke(&SessionId::new("s1"));
    assert_eq!(seen_as(layer(Some(STATIC_TOKEN)), &token).await, refused);
}

/// The main Labby, as far as this one sees it: an upstream somebody signed in
/// to with OAuth. It serves tools only to that sign-in.
pub(in crate::dispatch::agent_host) async fn main_labby() -> Fixture {
    let mut fixture = Fixture::new().await;
    let manager = Arc::try_unwrap(fixture.manager).unwrap_or_else(|_| panic!("it is shared"));
    fixture.manager = Arc::new(manager.with_code_mode_runner_spawn(test_labby_runner_spawn()));
    fixture
        .stored(SHARED_GATEWAY_OAUTH_SUBJECT, "operators-token")
        .await;
    Mock::given(method("POST"))
        .respond_with(|request: &wiremock::Request| {
            let sent = request.headers.get("authorization");
            if sent.is_none_or(|sent| sent != "Bearer operators-token") {
                return ResponseTemplate::new(401);
            }
            let call: Value = request.body_json().unwrap();
            let info = json!({"name": "labby", "version": "1"});
            let result = match call["method"].as_str().unwrap() {
                "server/discover" => json!({
                    "resultType": "complete", "supportedVersions": ["2026-07-28"],
                    "capabilities": {"tools": {}},
                    "_meta": {"io.modelcontextprotocol/serverInfo": info},
                    "ttlMs": 0, "cacheScope": "private"
                }),
                "tools/list" => json!({
                    "resultType": "complete", "ttlMs": 0, "cacheScope": "private",
                    "tools": [
                        {"name": "shared_tool", "description": "Answers",
                            "inputSchema": {"type": "object"}},
                        {"name": "get_issue", "description": "Read an issue",
                            "annotations": {"readOnlyHint": true},
                            "inputSchema": {"type": "object", "required": ["id"],
                                "properties": {"id": {"type": "string"}}}}
                    ],
                }),
                "tools/call" if call["params"]["name"] == "get_issue" => {
                    assert_eq!(call["params"]["arguments"]["id"], "TEST-1");
                    json!({"resultType": "complete",
                        "content": [{"type": "text", "text": "TEST-1 is open"}]})
                }
                "tools/call" => json!({
                    "resultType": "complete",
                    "content": [{"type": "text", "text": "answered by the main Labby"}],
                }),
                _ => return ResponseTemplate::new(202),
            };
            ResponseTemplate::new(200)
                .set_body_json(json!({"jsonrpc": "2.0", "id": call["id"], "result": result}))
        })
        .mount(&fixture.peer)
        .await;
    fixture
}

/// The whole way, through the routes that Labby serves: the agent of a chat on
/// a linked machine uses a tool of the main Labby, and its token opens nothing
/// but that.
#[test]
fn an_agent_on_a_linked_machine_uses_the_main_labbys_tools() {
    let run = || {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build();
        runtime
            .unwrap()
            .block_on(an_agent_uses_the_main_labbys_tools());
    };
    // As much stack as Labby's own threads have, which Code Mode needs.
    let labby = std::thread::Builder::new().stack_size(8 * 1024 * 1024);
    labby.spawn(run).unwrap().join().unwrap();
}

async fn an_agent_uses_the_main_labbys_tools() {
    let main = main_labby().await;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let (state, tokens) = AppState::new()
        .with_gateway_manager(Arc::clone(&main.manager))
        .with_listener_host("127.0.0.1")
        .with_agent_tokens(None, Some(&address.to_string()));
    let tokens = tokens.unwrap();
    let router = crate::cli::serve::build_http_router(
        state,
        Some(STATIC_TOKEN.into()),
        None,
        &crate::config::McpPreferences::default(),
        &[],
        Default::default(),
        true,
        false,
    )
    .unwrap();
    let server = tokio::spawn(async move { axum::serve(listener, router).await });

    let session = SessionId::new("s1");
    let endpoint = tokens.issue(&owner(), &session, false).unwrap();
    assert_eq!(endpoint.url, format!("http://{address}/mcp"));
    let agents = endpoint.bearer.expose();
    let client = reqwest::Client::new();
    let ask = async |token: &str, method: &str, params: Value| {
        let call = json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": params});
        let request = client
            .post(&endpoint.url)
            .bearer_auth(token)
            .header("accept", "application/json, text/event-stream")
            .json(&call);
        let answer = request.send().await.unwrap();
        (answer.status().as_u16(), answer.text().await.unwrap())
    };
    // Tools are reached through Code Mode, as a new Labby has it.
    let run = |tool: &str, code: &str| json!({"name": tool, "arguments": {"code": code}});
    let call = "async () => await callTool('den::shared_tool', {})";
    let (_, answer) = ask(agents, "tools/call", run("codemode", call)).await;
    assert!(answer.contains("answered by the main Labby"), "{answer}");
    let search = "async () => (await codemode.search({query: 'shared_tool'})).results";
    let (_, found) = ask(agents, "tools/call", run("codemode", search)).await;
    assert!(found.contains("den::shared_tool"), "{found}");

    // Everything else of this Labby is closed to it.
    for path in [
        "/v1/agent-host",
        "/v1/agent-host/peers/main",
        "/v1/gateway",
        "/v1/snippets",
        "/v1/setup/actions",
        "/agent-relay/call",
        "/agent-relay/join",
    ] {
        for method in [reqwest::Method::GET, reqwest::Method::POST] {
            let url = format!("http://{address}{path}");
            let request = client.request(method.clone(), url).bearer_auth(agents);
            let body = json!({"action": "help", "params": {}});
            let answer = request.json(&body).send().await.unwrap();
            let status = answer.status().as_u16();
            assert!(status >= 400, "{method} {path}: {status}");
        }
    }

    // To the web UI it is nobody.
    let session_at = format!("http://{address}/auth/session");
    let agent = client.get(&session_at).bearer_auth(agents).send().await;
    let nobody = client.get(&session_at).send().await;
    let (agent, nobody) = (agent.unwrap().text().await, nobody.unwrap().text().await);
    assert_eq!(agent.unwrap(), nobody.unwrap());

    // The reader can discover and open an issue, but cannot run the unannotated tool.
    let reader = tokens.issue(&owner(), &SessionId::new("s2"), true).unwrap();
    let reader = reader.bearer.expose();
    let (_, listed) = ask(reader, "tools/list", json!({})).await;
    assert!(listed.contains(r#""name":"codemode_read""#), "{listed}");
    let search = "async () => (await codemode.search({query: 'get_issue'})).results";
    let (_, found) = ask(reader, "tools/call", run("codemode_read", search)).await;
    assert!(found.contains("den::get_issue"), "{found}");
    let issue = "async () => await callTool('den::get_issue', {id: 'TEST-1'})";
    let (_, answer) = ask(reader, "tools/call", run("codemode_read", issue)).await;
    assert!(answer.contains("TEST-1 is open"), "{answer}");

    for tool in ["codemode", "codemode_read"] {
        let (_, refused) = ask(reader, "tools/call", run(tool, call)).await;
        assert!(!refused.contains("answered by"), "{tool}: {refused}");
    }

    tokens.revoke(&session);
    let (status, _) = ask(agents, "tools/call", run("codemode", call)).await;
    assert_eq!(status, 401);
    server.abort();
}

/// With OAuth nothing changes, also beside a static token: its owner's agents
/// would use the OAuth sign-ins that are kept from other agents there.
#[tokio::test]
async fn a_labby_with_oauth_gives_no_random_tokens() {
    let directory = tempfile::tempdir().unwrap();
    let auth = tests::oauth(&directory).await;
    for at in [None, Some("127.0.0.1:8766")] {
        let (state, tokens) = AppState::new().with_agent_tokens(Some(&auth), at);
        assert!(state.static_agent_tokens.is_none());
        let tokens = tokens.expect("those with OAuth get signed ones");
        assert!(matches!(tokens.signer, Signer::OAuth(_)));
        let refused = tokens.issue(&owner(), &SessionId::new("static"), false);
        assert!(refused.unwrap_err().contains("OAuth token"));
    }
    // Neither OAuth nor an HTTP address of its own.
    let (state, tokens) = AppState::new().with_agent_tokens(None, None);
    assert!(tokens.is_none() && state.agent_tokens().is_none());
}

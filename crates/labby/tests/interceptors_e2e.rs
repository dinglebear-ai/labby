//! Interceptors (SEP-2624) hosted by a real server, around every way a call
//! passes through a real Labby.
#![cfg(all(feature = "gateway", feature = "proxy-testkit"))]
#![allow(dead_code, clippy::panic)]

#[path = "support/evidence.rs"]
mod evidence;
#[path = "support/live_labby.rs"]
mod live_labby;

use std::path::Path;
use std::time::Duration;

use labby_gateway::upstream::http_client::BodyCappedHttpClient;
use live_labby::{LiveLabbyBuilder, LiveLabbyGuard};
use rmcp::RoleClient;
use rmcp::model::{
    CallToolRequestParams, CallToolResult, ErrorData, GetPromptRequestParams, ProtocolVersion,
    ReadResourceRequestParams,
};
use rmcp::service::{ClientLifecycleMode, ClientServiceExt, RunningService, ServiceError};
use rmcp::transport::streamable_http_client::{
    StreamableHttpClientTransportConfig, StreamableHttpClientWorker,
};
use serde_json::{Value, json};

const TOKEN: &str = "interceptors-e2e-disposable-token";
type Client = RunningService<RoleClient, ()>;

/// `files` has the tools, `guard` the interceptors.
fn config(journal: &Path, code_mode: bool, interceptors: &str) -> String {
    let fixture = json!(env!("CARGO_BIN_EXE_stdio-mcp-fixture"));
    let journal = json!(journal);
    format!(
        "[code_mode]\nenabled = {code_mode}\ntimeout_ms = 30000\n\
         [gateway]\nextra_stdio_commands = [{fixture}]\n\
         [[upstream]]\nname = \"files\"\ncommand = {fixture}\nargs = [\"--forge\"]\n\
         proxy_resources = true\nproxy_prompts = true\n\
         [[upstream]]\nname = \"guard\"\ncommand = {fixture}\nargs = [\"--interceptors\", {journal}]\n\
         expose_tools = []\n{interceptors}"
    )
}

const ALL: &str = r#"
[mcp.extensions.interceptors]
enabled = true
[[mcp.extensions.interceptors.use]]
server = "guard"
name = "no-secrets"
[[mcp.extensions.interceptors.use]]
server = "guard"
name = "shout"
only_servers = ["files"]
[[mcp.extensions.interceptors.use]]
server = "guard"
name = "stamp"
only_servers = ["files"]
[[mcp.extensions.interceptors.use]]
server = "guard"
name = "journal"
"#;

async fn start(config: String) -> (LiveLabbyGuard, Client) {
    drop(rustls::crypto::ring::default_provider().install_default());
    let labby = LiveLabbyBuilder::new()
        .env("LABBY_MCP_HTTP_TOKEN", TOKEN)
        .env("LABBY_E2E_BOOTSTRAP_STATIC_OWNER", "1")
        .config(config)
        .start()
        .await
        .expect("Labby starts");
    let mut transport = StreamableHttpClientTransportConfig::with_uri(format!(
        "{}/mcp",
        labby.connection().base_url
    ));
    transport.auth_header = Some(TOKEN.into());
    let worker = StreamableHttpClientWorker::new(
        BodyCappedHttpClient::new(reqwest::Client::new(), 8 * 1024 * 1024),
        transport,
    );
    let client = ()
        .serve_with_lifecycle(
            worker,
            ClientLifecycleMode::Discover {
                preferred_versions: vec![ProtocolVersion::V_2026_07_28],
            },
        )
        .await
        .expect("connects to Labby");
    (labby, client)
}

async fn finish(labby: LiveLabbyGuard, client: Client) {
    drop(client);
    let cleanup = labby.finish().await;
    assert!(cleanup.is_clean(), "cleanup: {cleanup:?}");
}

async fn call(client: &Client, tool: &str, arguments: Value) -> Result<CallToolResult, ErrorData> {
    let request = CallToolRequestParams::new(tool.to_owned())
        .with_arguments(arguments.as_object().expect("object").clone());
    mcp(
        tokio::time::timeout(Duration::from_secs(40), client.call_tool(request))
            .await
            .expect("call finishes"),
    )
}

fn mcp<T>(result: Result<T, ServiceError>) -> Result<T, ErrorData> {
    result.map_err(|error| match error {
        ServiceError::McpError(error) => error,
        other => panic!("not an MCP error: {other}"),
    })
}

fn text(result: &CallToolResult) -> Value {
    let text = &result.content[0].as_text().expect("text").text;
    serde_json::from_str(text).unwrap_or_else(|_| json!(text))
}

fn assert_refused<T: std::fmt::Debug>(result: Result<T, ErrorData>) {
    let error = result.expect_err("refused");
    assert_eq!(error.code.0, -32602, "{error:?}");
    let data = error.data.expect("data");
    assert_eq!(data["kind"], "interceptor_refused");
    assert_eq!(data["validationErrors"][0]["message"], "holds a secret");
}

/// The journal once it holds COUNT lines: recorders run in the background.
async fn journal(path: &Path, count: usize) -> Vec<Value> {
    for _ in 0..100 {
        let lines: Vec<Value> = std::fs::read_to_string(path)
            .unwrap_or_default()
            .lines()
            .filter_map(|line| serde_json::from_str(line).ok())
            .collect();
        if lines.len() >= count {
            return lines;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("the journal never held {count} lines");
}

async fn run(client: &Client, code: &str) -> Value {
    let result = call(client, "codemode", json!({ "code": code }))
        .await
        .expect("codemode answers");
    text(&result)
}

#[tokio::test(flavor = "multi_thread")]
async fn direct_calls_prompts_resources_and_labbys_own_tools_are_intercepted() {
    let scratch = tempfile::tempdir().expect("scratch");
    let path = scratch.path().join("journal");
    let (labby, client) = start(config(&path, false, ALL)).await;

    let result = call(&client, "forge.safe", json!({ "query": "hi" }))
        .await
        .expect("passes");
    assert_eq!(text(&result)["arguments"]["query"], "HI");
    assert_eq!(result.meta.expect("meta").0["stamped"], true);
    let lines = journal(&path, 2).await;
    let request = lines
        .iter()
        .find(|line| line["phase"] == "request")
        .expect("request");
    assert_eq!(
        request["payload"],
        json!({ "name": "forge.safe", "arguments": { "query": "HI" } })
    );
    assert_eq!(request["target"], "files");
    assert!(request["context"]["traceId"].is_string(), "{request}");
    let response = lines
        .iter()
        .find(|line| line["phase"] == "response")
        .expect("response");
    assert_eq!(response["payload"]["_meta"]["stamped"], true);

    assert_refused(call(&client, "forge.safe", json!({ "query": "SECRET" })).await);
    assert_refused(
        call(
            &client,
            "gateway",
            json!({ "action": "gateway.status", "params": { "name": "SECRET" } }),
        )
        .await,
    );
    let prompt = GetPromptRequestParams::new("files/fixture.prompt").with_arguments(
        json!({ "topic": "SECRET" })
            .as_object()
            .expect("object")
            .clone(),
    );
    assert_refused(mcp(client.get_prompt(prompt).await));
    mcp(client
        .get_prompt(GetPromptRequestParams::new("files/fixture.prompt"))
        .await)
    .expect("an innocent prompt passes");
    let read = |uri: &str| ReadResourceRequestParams::new(format!("lab://upstream/files/{uri}"));
    assert_refused(mcp(client.read_resource(read("fixture://SECRET")).await));
    mcp(client.read_resource(read("fixture://status")).await).expect("an innocent read passes");
    assert!(
        journal(&path, 2)
            .await
            .iter()
            .all(|line| !line.to_string().contains("SECRET")),
        "a refused call reaches no recorder"
    );

    let status = call(
        &client,
        "gateway",
        json!({ "action": "gateway.interceptors.status" }),
    )
    .await
    .expect("status");
    let status = text(&status).to_string();
    assert!(
        status.contains("no-secrets") && status.contains("refused"),
        "{status}"
    );
    finish(labby, client).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn code_mode_runs_and_every_call_inside_them_are_intercepted() {
    let scratch = tempfile::tempdir().expect("scratch");
    let path = scratch.path().join("journal");
    let (labby, client) = start(config(&path, true, ALL)).await;

    let answer = run(
        &client,
        "async () => await callTool('files::forge.safe', { query: 'hi' })",
    )
    .await;
    assert_eq!(answer["result"]["arguments"]["query"], "HI", "{answer}");

    // The run itself is a call of Labby's own tool.
    assert_refused(
        call(
            &client,
            "codemode",
            json!({ "code": "async () => 'SECRET'" }),
        )
        .await,
    );
    for inner in [
        "callTool('files::forge.safe', { query: word })",
        "callTool('labby::gateway', { action: 'gateway.status', params: { name: word } })",
        "codemode.readResource('lab://upstream/files/fixture://' + word)",
        "codemode.getPrompt('files/fixture.prompt', { topic: word })",
    ] {
        let code = format!(
            "async () => {{ const word = 'SEC' + 'RET'; try {{ await {inner}; return 'passed'; }} \
             catch (error) {{ return String(error.message).includes('interceptor_refused') ? 'refused' : String(error.message).replaceAll(word, '*'); }} }}"
        );
        let answer = run(&client, &code).await;
        assert_eq!(answer["result"], "refused", "{inner}: {answer}");
    }
    finish(labby, client).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn nothing_is_intercepted_while_the_setting_is_off() {
    let scratch = tempfile::tempdir().expect("scratch");
    let path = scratch.path().join("journal");
    let off = ALL.replace("enabled = true", "enabled = false");
    let (labby, client) = start(config(&path, false, &off)).await;
    let result = call(&client, "forge.safe", json!({ "query": "SECRET hi" }))
        .await
        .expect("passes");
    assert_eq!(text(&result)["arguments"]["query"], "SECRET hi");
    assert!(!path.exists());
    finish(labby, client).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_required_interceptor_that_is_missing_stops_only_what_it_covers() {
    let scratch = tempfile::tempdir().expect("scratch");
    let path = scratch.path().join("journal");
    let missing = r#"
[mcp.extensions.interceptors]
enabled = true
[[mcp.extensions.interceptors.use]]
server = "guard"
name = "nobody"
only_servers = ["files"]
"#;
    let (labby, client) = start(config(&path, false, missing)).await;
    let error = call(&client, "forge.safe", json!({ "query": "hi" }))
        .await
        .expect_err("held back");
    assert_eq!(error.data.expect("data")["kind"], "interceptor_failed");
    assert!(error.message.contains("nobody"), "{}", error.message);
    call(&client, "gateway", json!({ "action": "gateway.status" }))
        .await
        .expect("Labby's own tools are not covered");
    finish(labby, client).await;
}

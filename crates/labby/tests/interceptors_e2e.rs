//! Interceptors (SEP-2624) hosted by a real server, around every way a call
//! passes through a real Labby.
#![cfg(all(feature = "gateway", feature = "proxy-testkit"))]
#![allow(dead_code, clippy::panic)]

#[path = "support/evidence.rs"]
mod evidence;
#[path = "support/live_labby.rs"]
mod live_labby;

use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use labby_gateway::upstream::http_client::BodyCappedHttpClient;
use live_labby::{LiveLabbyBuilder, LiveLabbyGuard};
use rmcp::model::{
    CallToolRequestParams, CallToolResult, ClientCapabilities, ClientConfig, ElicitRequestParams,
    ElicitResult, ElicitationAction, ElicitationCapability, ErrorData, FormElicitationCapability,
    GetPromptRequestParams, Implementation, ProtocolVersion, ReadResourceRequestParams,
};
use rmcp::service::{
    ClientLifecycleMode, ClientServiceExt, RequestContext, RunningService, ServiceError,
};
use rmcp::transport::streamable_http_client::{
    StreamableHttpClientTransportConfig, StreamableHttpClientWorker,
};
use rmcp::{ClientHandler, RoleClient};
use serde_json::{Value, json};

const TOKEN: &str = "interceptors-e2e-disposable-token";
type Client = RunningService<RoleClient, ()>;

/// A client whose person says no to the first COUNT questions, then yes.
#[derive(Clone)]
struct Person {
    says_no: Arc<Mutex<usize>>,
    asked: Arc<Mutex<Vec<String>>>,
}

impl ClientHandler for Person {
    fn get_info(&self) -> ClientConfig {
        ClientConfig::new(
            ClientCapabilities::builder()
                .enable_elicitation_with(
                    ElicitationCapability::new().with_form(FormElicitationCapability::new()),
                )
                .build(),
            Implementation::new("interceptors-e2e", "1"),
        )
    }

    async fn create_elicitation(
        &self,
        request: ElicitRequestParams,
        _context: RequestContext<RoleClient>,
    ) -> Result<ElicitResult, ErrorData> {
        if let ElicitRequestParams::FormElicitationParams { message, .. } = request {
            self.asked.lock().expect("questions").push(message);
        }
        let mut says_no = self.says_no.lock().expect("answers");
        if *says_no > 0 {
            *says_no -= 1;
            return Ok(ElicitResult::new(ElicitationAction::Decline));
        }
        Ok(ElicitResult::new(ElicitationAction::Accept).with_content(json!({ "confirm": true })))
    }
}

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
         expose_tools = []\n\
         [[upstream]]\nname = \"spare\"\ncommand = {fixture}\n{interceptors}"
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
    start_with(config, ()).await
}

async fn start_with<H: ClientHandler>(
    config: String,
    handler: H,
) -> (LiveLabbyGuard, RunningService<RoleClient, H>) {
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
    let client = handler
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

async fn finish<H: ClientHandler>(labby: LiveLabbyGuard, client: RunningService<RoleClient, H>) {
    drop(client);
    let cleanup = labby.finish().await;
    assert!(cleanup.is_clean(), "cleanup: {cleanup:?}");
}

async fn call<H: ClientHandler>(
    client: &RunningService<RoleClient, H>,
    tool: &str,
    arguments: Value,
) -> Result<CallToolResult, ErrorData> {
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

#[track_caller]
fn assert_refused<T: std::fmt::Debug>(result: Result<T, ErrorData>) {
    let error = result.expect_err("refused");
    assert_eq!(error.code.0, -32602, "{error:?}");
    let data = error.data.clone().unwrap_or_default();
    assert!(data.is_object(), "{error:?}");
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

async fn run<H: ClientHandler>(client: &RunningService<RoleClient, H>, code: &str) -> Value {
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
    // A run reports the arguments of its calls, so its own answer would be
    // refused for the word that the calls below use.
    let requests = ALL.replacen(
        "name = \"no-secrets\"",
        "name = \"no-secrets\"\nhooks = [{ events = [\"*\"], phase = \"request\" }]",
        1,
    );
    let (labby, client) = start(config(&path, true, &requests)).await;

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
        "codemode.readSkill('skill://labby/' + word + '/SKILL.md')",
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

#[tokio::test(flavor = "multi_thread")]
async fn a_refused_answer_is_withheld_in_direct_calls_and_code_mode() {
    let answers = r#"
[mcp.extensions.interceptors]
enabled = true
[[mcp.extensions.interceptors.use]]
server = "guard"
name = "no-secrets"
only_servers = ["files"]
hooks = [{ events = ["tools/call"], phase = "response" }]
"#;
    let scratch = tempfile::tempdir().expect("scratch");
    let path = scratch.path().join("journal");
    let (labby, client) = start(config(&path, false, answers)).await;
    // The tool repeats its arguments in its answer.
    let error = call(&client, "forge.safe", json!({ "query": "SECRET" }))
        .await
        .expect_err("withheld");
    assert!(!error.message.contains("SECRET"), "{error:?}");
    assert_eq!(error.data.expect("data")["side_effects"], "possible");
    finish(labby, client).await;

    let (labby, client) = start(config(&path, true, answers)).await;
    let answer = run(
        &client,
        "async () => { try { return await callTool('files::forge.safe', { query: 'SECRET' }); } \
         catch (error) { const e = JSON.parse(error.message); return [e.kind, e.side_effects]; } }",
    )
    .await;
    assert_eq!(
        answer["result"],
        json!(["interceptor_refused", "possible"]),
        "{answer}"
    );
    finish(labby, client).await;
}

/// The setting applies when the file is saved, and outlives a change that the
/// gateway writes itself.
#[tokio::test(flavor = "multi_thread")]
async fn saving_the_setting_and_editing_the_gateway_keep_interceptors_as_set() {
    let scratch = tempfile::tempdir().expect("scratch");
    let path = scratch.path().join("journal");
    let off = config(
        &path,
        false,
        &ALL.replace("enabled = true", "enabled = false"),
    );
    let (labby, client) = start(off).await;
    let secret = || call(&client, "forge.safe", json!({ "query": "SECRET" }));
    secret().await.expect("off");

    let file = labby.root().join("labby-home/config.toml");
    let saved = std::fs::read_to_string(&file).expect("config");
    std::fs::write(
        &file,
        saved.replace(
            "[mcp.extensions.interceptors]\nenabled = false",
            "[mcp.extensions.interceptors]\nenabled = true",
        ),
    )
    .expect("save");
    let mut refused = secret().await;
    for _ in 0..100 {
        if refused.is_err() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
        refused = secret().await;
    }
    assert_refused(refused);

    for action in ["gateway.reload", "gateway.mcp.disable"] {
        let params = if action == "gateway.reload" {
            json!({})
        } else {
            json!({ "name": "spare" })
        };
        call(
            &client,
            "gateway",
            json!({ "action": action, "params": params }),
        )
        .await
        .unwrap_or_else(|error| panic!("{action}: {error:?}"));
        assert_refused(secret().await);
    }
    finish(labby, client).await;
}

/// NAME around Labby's own tools only.
fn around_labby(name: &str) -> String {
    format!(
        "[mcp.extensions.interceptors]\nenabled = true\n\
         [[mcp.extensions.interceptors.use]]\nserver = \"guard\"\nname = \"{name}\"\n\
         only_servers = [\"labby\"]\n"
    )
}

#[tokio::test(flavor = "multi_thread")]
async fn a_change_cannot_take_a_run_past_its_limits() {
    let scratch = tempfile::tempdir().expect("scratch");
    let path = scratch.path().join("journal");

    let (labby, client) = start(config(&path, true, &around_labby("grow"))).await;
    let error = call(&client, "codemode", json!({ "code": "async () => 'hi'" }))
        .await
        .expect_err("the grown answer exceeds the response budget");
    let data = error.data.clone().unwrap_or_default();
    assert_eq!(data["kind"], "interceptor_failed", "{error:?}");
    assert_eq!(data["side_effects"], "possible", "{error:?}");
    assert_eq!(data["recovery"]["same_arguments"], "never", "{error:?}");
    assert!(error.message.contains("larger than"), "{error:?}");
    finish(labby, client).await;

    let (labby, client) = start(config(&path, true, &around_labby("nest"))).await;
    let result = call(
        &client,
        "codemode",
        json!({
            "code": "async () => { try { return await callTool('labby::snippets', { action: 'snippets.list' }) } catch (error) { return String(error.message) } }",
            "upstreams": ["labby"],
        }),
    )
    .await
    .expect("codemode answers");
    let answer = text(&result).to_string();
    assert!(answer.contains("nested Code Mode run"), "{answer}");
    finish(labby, client).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_skill_file_read_in_code_mode_is_a_resource_to_interceptors() {
    let scratch = tempfile::tempdir().expect("scratch");
    let path = scratch.path().join("journal");
    let blank = around_labby("blank").replace("only_servers = [\"labby\"]\n", "");
    let (labby, client) = start(config(&path, true, &blank)).await;
    let answer = run(
        &client,
        "async () => await codemode.readSkill('skill://labby/using-labby/SKILL.md')",
    )
    .await;
    assert_eq!(answer["result"]["text"], "blanked", "{answer}");
    finish(labby, client).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_person_is_asked_about_what_is_sent_and_recorders_hear_only_of_that() {
    let scratch = tempfile::tempdir().expect("scratch");
    let path = scratch.path().join("journal");
    let settings = r#"
[mcp.extensions.labels]
enabled = true
irreversible = ["files::forge.safe", "labby::snippets"]
[mcp.extensions.interceptors]
enabled = true
[[mcp.extensions.interceptors.use]]
server = "guard"
name = "shout"
only_servers = ["files"]
[[mcp.extensions.interceptors.use]]
server = "guard"
name = "nest"
only_servers = ["labby"]
[[mcp.extensions.interceptors.use]]
server = "guard"
name = "journal"
"#;
    let person = Person {
        says_no: Arc::new(Mutex::new(2)),
        asked: Arc::default(),
    };
    let asked = Arc::clone(&person.asked);
    let (labby, client) = start_with(config(&path, true, settings), person).await;
    let recorded = async |tool: &str, count: usize| {
        let lines = journal(&path, count).await;
        let of_tool = |line: &&Value| line["payload"]["name"] == tool;
        lines.iter().filter(of_tool).cloned().collect::<Vec<_>>()
    };

    let attempt = |inner: &str| {
        format!(
            "async () => {{ try {{ return await {inner} }} catch (error) {{ return String(error.message) }} }}"
        )
    };
    let send = attempt("callTool('files::forge.safe', { query: 'hi' })");
    for (code, shown, tool) in [
        (send.clone(), "HI", "forge.safe"),
        (
            attempt("callTool('labby::snippets', { action: 'snippets.list' })"),
            "snippets.exec",
            "snippets",
        ),
    ] {
        let answer = run(&client, &code).await;
        let question = asked.lock().expect("questions").pop().expect("a question");
        assert!(question.contains(shown), "{question}");
        assert!(answer["result"].is_string(), "{answer}");
        assert_eq!(recorded(tool, 1).await, Vec::<Value>::new());
    }

    let answer = run(&client, &send).await;
    assert_eq!(answer["result"]["arguments"]["query"], "HI", "{answer}");
    let question = asked.lock().expect("questions").pop().expect("a question");
    assert!(question.contains("HI"), "{question}");
    // Three runs and one call, each with its answer.
    let sent = recorded("forge.safe", 8).await;
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert_eq!(sent[0]["payload"]["arguments"]["query"], "HI", "{sent:?}");
    assert_eq!(recorded("snippets", 8).await, Vec::<Value>::new());
    finish(labby, client).await;
}

/// A write, delete or search of a resource shows and changes the same things as
/// the tools and reads around it, so the same interceptors cover it.
#[tokio::test(flavor = "multi_thread")]
async fn stash_files_and_skill_prompts_are_covered_like_tools_and_reads() {
    let scratch = tempfile::tempdir().expect("scratch");
    let path = scratch.path().join("journal");
    let settings = r#"
[mcp.extensions.filesystems]
enabled = true
[mcp.extensions.interceptors]
enabled = true
[[mcp.extensions.interceptors.use]]
server = "guard"
name = "no-secrets"
hooks = [{ events = ["*"], phase = "request" }]
[[mcp.extensions.interceptors.use]]
server = "guard"
name = "blank"
"#;
    let (labby, client) = start(config(&path, true, settings)).await;
    let write = |text: &str| {
        format!(
            "async () => {{ try {{ const made = await codemode.writeResource('stash://me/tree/a.md', {text}, {{ ifNoneMatch: '*' }}); return made.changes[0].effect; }} \
             catch (error) {{ return String(error.message).includes('interceptor_refused') ? 'refused' : String(error.message); }} }}"
        )
    };
    let answer = run(&client, &write("'SEC' + 'RET'")).await;
    assert_eq!(answer["result"], "refused", "{answer}");
    let answer = run(&client, &write("'a walrus'")).await;
    assert_eq!(answer["result"], "created", "{answer}");

    let direct = rmcp::model::CustomRequest::new(
        "resources/write",
        Some(json!({
            "uri": "stash://me/tree/b.md", "contents": { "text": "SECRET" }, "ifNoneMatch": "*",
        })),
    );
    let sent = client
        .send_request(rmcp::model::ClientRequest::CustomRequest(direct))
        .await;
    assert_refused(mcp(sent));

    let answer = run(
        &client,
        "async () => (await codemode.searchResources('stash://me/tree', { query: 'walrus' })).resources.map(file => file._meta['ai.dinglebear.labby/snippet'])",
    )
    .await;
    assert_eq!(answer["result"], json!(["blanked"]), "{answer}");

    let prompt = GetPromptRequestParams::new("use-skill").with_arguments(
        json!({ "skill": "skill://labby/using-labby/SKILL.md" })
            .as_object()
            .expect("object")
            .clone(),
    );
    let prompt = json!(mcp(client.get_prompt(prompt).await).expect("the prompt"));
    assert!(
        prompt.to_string().contains("<skill>\\nblanked\\n</skill>"),
        "{prompt}"
    );
    finish(labby, client).await;
}

/// A rule for the `stash` tool also holds for a script that writes without it.
#[tokio::test(flavor = "multi_thread")]
async fn a_script_asks_before_it_writes_where_the_stash_tool_would() {
    let scratch = tempfile::tempdir().expect("scratch");
    let path = scratch.path().join("journal");
    let settings = r#"
[mcp.extensions.filesystems]
enabled = true
[mcp.extensions.labels]
enabled = true
irreversible = ["labby::stash"]
"#;
    let person = Person {
        says_no: Arc::new(Mutex::new(1)),
        asked: Arc::default(),
    };
    let asked = Arc::clone(&person.asked);
    let (labby, client) = start_with(config(&path, true, settings), person).await;
    let write = "async () => { try { await codemode.writeResource('stash://me/tree/a.md', 'a walrus', { ifNoneMatch: '*' }); return 'written'; } catch (error) { return 'no'; } }";
    for said in ["no", "written"] {
        let answer = run(&client, write).await;
        assert_eq!(answer["result"], said, "{answer}");
        let question = asked.lock().expect("questions").pop().expect("a question");
        assert!(question.contains("labby::stash"), "{question}");
    }
    let search = call(
        &client,
        "codemode",
        json!({ "code": "async () => await codemode.searchResources('stash://me/tree', { query: 'walrus' })" }),
    )
    .await
    .expect("a search");
    let labels = &search.meta.expect("labels").0["io.modelcontextprotocol/data-labels"];
    assert_eq!(labels["schemes"]["basic.v1"]["sensitive"], true, "{labels}");
    finish(labby, client).await;
}

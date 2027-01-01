//! Two or more real Labbys linked over HTTP: agents on the first find and call
//! what is behind the second by its own names.
#![cfg(all(feature = "gateway", feature = "proxy-testkit"))]
#![allow(dead_code, clippy::panic)]

#[path = "support/evidence.rs"]
mod evidence;
#[path = "support/live_labby.rs"]
mod live_labby;

use std::sync::{Arc, Mutex};
use std::time::Duration;

use labby_gateway::upstream::http_client::BodyCappedHttpClient;
use live_labby::{LiveLabbyBuilder, LiveLabbyGuard};
use rmcp::model::{
    CallToolRequestParams, CallToolResult, ClientCapabilities, ClientConfig, ClientRequest,
    CustomRequest, ElicitRequestParams, ElicitResult, ElicitationAction, ElicitationCapability,
    ErrorData, FormElicitationCapability, Implementation, ProtocolVersion,
    ReadResourceRequestParams, ResourceContents,
};
use rmcp::service::{ClientLifecycleMode, ClientServiceExt, RequestContext, RunningService};
use rmcp::transport::streamable_http_client::{
    StreamableHttpClientTransportConfig, StreamableHttpClientWorker,
};
use rmcp::{ClientHandler, RoleClient};
use serde_json::{Value, json};

const TOKEN: &str = "linked-e2e-disposable-token";

fn builder(config: String) -> LiveLabbyBuilder {
    LiveLabbyBuilder::new()
        .env("LABBY_MCP_HTTP_TOKEN", TOKEN)
        .env("LINKED_E2E_TOKEN", TOKEN)
        .env("LABBY_E2E_BOOTSTRAP_STATIC_OWNER", "1")
        .config(config)
}

fn code_mode() -> String {
    let fixture = json!(env!("CARGO_BIN_EXE_stdio-mcp-fixture"));
    format!(
        "[code_mode]\nenabled = true\ntimeout_ms = 30000\n[gateway]\nextra_stdio_commands = [{fixture}]\n"
    )
}

/// A server of the fixture's tools under NAME.
fn fixture(name: &str) -> String {
    let fixture = json!(env!("CARGO_BIN_EXE_stdio-mcp-fixture"));
    format!(
        "[[upstream]]\nname = \"{name}\"\ncommand = {fixture}\nargs = [\"--forge\"]\nproxy_resources = true\nproxy_prompts = true\n"
    )
}

/// A link to the Labby at BASE_URL under NAME.
fn link(name: &str, base_url: &str, extra: &str) -> String {
    format!(
        "[[upstream]]\nname = \"{name}\"\nurl = \"{base_url}/mcp\"\nbearer_token_env = \"LINKED_E2E_TOKEN\"\nproxy_resources = true\nproxy_prompts = true\n{extra}\n"
    )
}

type Client = RunningService<RoleClient, Person>;

/// A client whose person answers every question with yes.
#[derive(Clone, Default)]
struct Person {
    asked: Arc<Mutex<Vec<String>>>,
}

impl ClientHandler for Person {
    fn get_info(&self) -> ClientConfig {
        ClientConfig::new(
            ClientCapabilities::builder()
                .enable_elicitation_with(
                    ElicitationCapability::new()
                        .with_form(FormElicitationCapability::new().with_schema_validation(true)),
                )
                .build(),
            Implementation::new("linked-e2e", "1"),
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
        Ok(ElicitResult::new(ElicitationAction::Accept).with_content(json!({ "ok": true })))
    }
}

async fn connect(labby: &LiveLabbyGuard) -> Client {
    drop(rustls::crypto::ring::default_provider().install_default());
    let mut config = StreamableHttpClientTransportConfig::with_uri(format!(
        "{}/mcp",
        labby.connection().base_url
    ));
    config.auth_header = Some(TOKEN.into());
    let worker = StreamableHttpClientWorker::new(
        BodyCappedHttpClient::new(reqwest::Client::new(), 8 * 1024 * 1024),
        config,
    );
    Person::default()
        .serve_with_lifecycle(
            worker,
            ClientLifecycleMode::Discover {
                preferred_versions: vec![ProtocolVersion::V_2026_07_28],
            },
        )
        .await
        .expect("connects to Labby")
}

async fn call(client: &Client, tool: &str, arguments: Value) -> CallToolResult {
    let request = CallToolRequestParams::new(tool.to_owned())
        .with_arguments(arguments.as_object().expect("object").clone());
    tokio::time::timeout(Duration::from_secs(40), client.call_tool(request))
        .await
        .expect("call finishes")
        .expect("call answers")
}

/// The whole envelope of one Code Mode run.
async fn envelope(client: &Client, tool: &str, arguments: Value) -> Value {
    let result = call(client, tool, arguments).await;
    let text = result.content[0].as_text().expect("text").text.clone();
    serde_json::from_str(&text).unwrap_or(Value::String(text))
}

/// What a failed run says.
async fn failure(client: &Client, code: &str) -> String {
    let envelope = envelope(client, "codemode", json!({ "code": code })).await;
    assert!(
        envelope.get("error").is_some() || envelope.get("kind").is_some(),
        "should fail: {envelope}"
    );
    envelope.to_string()
}

/// What CODE returned.
async fn run(client: &Client, code: &str) -> Value {
    let envelope = envelope(client, "codemode", json!({ "code": code })).await;
    envelope
        .get("result")
        .cloned()
        .unwrap_or_else(|| panic!("run failed: {envelope}"))
}

/// Ids that `codemode.search` finds for QUERY.
async fn search_ids(client: &Client, query: &str) -> Vec<String> {
    let found = run(
        client,
        &format!("async () => await codemode.search({{ query: {query:?}, limit: 50 }})"),
    )
    .await;
    let results = found.get("results").unwrap_or(&found);
    results
        .as_array()
        .unwrap_or_else(|| panic!("search answers a list: {found}"))
        .iter()
        .filter_map(|entry| {
            entry["id"]
                .as_str()
                .or_else(|| entry["path"].as_str())
                .map(str::to_owned)
        })
        .collect()
}

async fn start(config: String) -> LiveLabbyGuard {
    builder(config).start().await.expect("Labby starts")
}

async fn finish(labbys: Vec<LiveLabbyGuard>) {
    for labby in labbys {
        let cleanup = labby.finish().await;
        assert!(cleanup.is_clean(), "cleanup: {cleanup:?}");
    }
}

/// The reported bug: a chat on the first Labby saw the second as one server
/// with two tools, so a search for a tool behind it found nothing.
#[tokio::test(flavor = "multi_thread")]
async fn search_and_call_reach_tools_behind_a_linked_labby_by_their_own_names() {
    let leaf = start(code_mode() + &fixture("tracker")).await;
    let near = start(code_mode() + &link("main", &leaf.connection().base_url, "")).await;
    let client = connect(&near).await;

    let ids = search_ids(&client, "safe primitive forge tool").await;
    assert!(ids.contains(&"tracker::forge.safe".to_owned()), "{ids:?}");

    let answer = run(
        &client,
        "async () => await callTool('tracker::forge.safe', { query: 'hi' })",
    )
    .await;
    assert_eq!(answer["tool"], "forge.safe", "{answer}");
    assert_eq!(answer["arguments"]["query"], "hi", "{answer}");

    // A tool's own page, its helper in `codemode.*`, and a filter by its name.
    let page = run(
        &client,
        "async () => await codemode.describe('tracker::forge.safe')",
    )
    .await
    .to_string();
    assert!(page.contains("enabled"), "{page}");
    let answer = envelope(
        &client,
        "codemode",
        json!({
            "upstreams": ["tracker"],
            "code": "async () => (await callTool('tracker::forge.safe', {})).tool",
        }),
    )
    .await;
    assert_eq!(answer["result"], "forge.safe", "{answer}");
    // `main.` in front always works, also where the short name does.
    let answer = run(
        &client,
        "async () => await callTool('main.tracker::forge.safe', {})",
    )
    .await;
    assert_eq!(answer["tool"], "forge.safe", "{answer}");
    // Raw tools stay hidden: nothing is added to what a chat lists.
    let listed = client.list_tools(None).await.expect("lists tools").tools;
    assert!(
        listed.iter().all(|tool| !tool.name.contains("forge")),
        "{listed:?}"
    );

    client.cancel().await.expect("client stops");
    finish(vec![near, leaf]).await;
}

/// What the second Labby keeps from its caller stays kept through the link.
#[tokio::test(flavor = "multi_thread")]
async fn a_link_shows_only_what_the_linked_labby_shows_its_caller() {
    let hidden = fixture("tracker") + "expose_tools = [\"forge.safe\", \"forge.destructive\"]\n";
    let leaf = start(code_mode() + &hidden + &fixture("notes")).await;
    let base = &leaf.connection().base_url;
    let near = start(
        code_mode()
            + &link(
                "main",
                base,
                "expose_tools = [\"codemode*\", \"tracker::*\"]",
            ),
    )
    .await;
    let client = connect(&near).await;

    let ids = search_ids(&client, "forge").await;
    assert!(ids.contains(&"tracker::forge.safe".to_owned()), "{ids:?}");
    // Hidden by the second Labby's own exposure, and by the link's.
    assert!(!ids.contains(&"tracker::forge.delay".to_owned()), "{ids:?}");
    assert!(ids.iter().all(|id| !id.starts_with("notes::")), "{ids:?}");
    for id in ["tracker::forge.delay", "notes::forge.safe"] {
        let error = failure(
            &client,
            &format!("async () => await callTool('{id}', {{}})"),
        )
        .await;
        assert!(error.contains("unknown_"), "{error}");
    }

    // A read-only run cannot reach a tool that writes, here or there.
    let read = |code: &'static str| envelope(&client, "codemode_read", json!({ "code": code }));
    let safe = read("async () => (await callTool('tracker::forge.safe', {})).tool").await;
    assert_eq!(safe["result"], "forge.safe", "{safe}");
    let denied = read("async () => await callTool('tracker::forge.destructive', {})").await;
    assert!(denied.to_string().contains("read-only"), "{denied}");

    // The second Labby checks a marked call itself: it is no way around it.
    let direct = connect(&leaf).await;
    let mut request = CallToolRequestParams::new("tracker::forge.delay");
    request.meta = serde_json::from_value(json!({
        "ai.dinglebear.labby/linked": { "hops": 1 }
    }))
    .ok();
    let refused = direct.call_tool(request).await.expect("answers");
    assert_eq!(refused.is_error, Some(true), "{refused:?}");

    direct.cancel().await.expect("client stops");
    client.cancel().await.expect("client stops");
    finish(vec![near, leaf]).await;
}

/// A name that both sides have means the one here. The other is `<link>.<name>`.
#[tokio::test(flavor = "multi_thread")]
async fn a_name_on_both_sides_means_the_local_one() {
    let leaf = start(
        code_mode()
            + &fixture("tracker")
                .replace("\"--forge\"", "\"--forge\", \"--schema-revision\", \"7\""),
    )
    .await;
    let near =
        start(code_mode() + &fixture("tracker") + &link("main", &leaf.connection().base_url, ""))
            .await;
    let client = connect(&near).await;

    let ids = search_ids(&client, "safe primitive forge tool").await;
    assert!(ids.contains(&"tracker::forge.safe".to_owned()), "{ids:?}");
    assert!(
        ids.contains(&"main.tracker::forge.safe".to_owned()),
        "{ids:?}"
    );
    let answer = run(
        &client,
        "async () => [(await callTool('tracker::forge.safe', {})).schema_revision, (await callTool('main.tracker::forge.safe', {})).schema_revision]",
    )
    .await;
    assert_eq!(answer, json!([1, 7]));

    client.cancel().await.expect("client stops");
    finish(vec![near, leaf]).await;
}

/// Questions, errors and results come through the extra hop as they are.
#[tokio::test(flavor = "multi_thread")]
async fn questions_and_errors_pass_through_two_links() {
    let asking = fixture("tracker") + "[upstream.env]\nFIXTURE_ELICIT = \"1\"\n";
    let leaf = start(code_mode() + &asking).await;
    let middle = start(code_mode() + &link("deep", &leaf.connection().base_url, "")).await;
    let near = start(code_mode() + &link("main", &middle.connection().base_url, "")).await;
    let client = connect(&near).await;

    let ids = search_ids(&client, "ask the caller to confirm").await;
    assert!(
        ids.contains(&"tracker::fixture.confirm".to_owned()),
        "{ids:?}"
    );
    let answer = run(
        &client,
        "async () => await callTool('tracker::fixture.confirm', { question: 'Ship it?' })",
    )
    .await;
    assert!(answer.to_string().contains("\"ok\":true"), "{answer}");
    assert_eq!(
        *client.service().asked.lock().expect("questions"),
        ["Ship it?"]
    );

    let error = failure(
        &client,
        "async () => await callTool('tracker::forge.error', {})",
    )
    .await;
    assert!(error.contains("forge_fixture_error"), "{error}");
    assert!(error.contains("tracker::forge.error"), "{error}");
    assert!(!error.contains("main::tracker"), "{error}");

    let answer = run(
        &client,
        "async () => { const prompt = await codemode.getPrompt('tracker/fixture.prompt'); const { resources } = await codemode.listResources('tracker'); const status = resources.find((entry) => entry.uri.endsWith('fixture://status')); return { prompt, status: await codemode.readResource(status.uri) }; }",
    )
    .await
    .to_string();
    assert!(answer.contains("fixture prompt result"), "{answer}");
    assert!(answer.contains("fixture-ready"), "{answer}");

    client.cancel().await.expect("client stops");
    finish(vec![near, middle, leaf]).await;
}

/// A Labby without Code Mode is an ordinary server to the ones further away.
#[tokio::test(flavor = "multi_thread")]
async fn tools_of_a_labby_without_code_mode_pass_through_a_link() {
    let plain = code_mode().replace("enabled = true", "enabled = false");
    let leaf = start(plain + &fixture("tracker")).await;
    let middle = start(code_mode() + &link("deep", &leaf.connection().base_url, "")).await;
    let near = start(code_mode() + &link("main", &middle.connection().base_url, "")).await;
    let client = connect(&near).await;

    let ids = search_ids(&client, "safe primitive forge tool").await;
    assert!(ids.contains(&"deep::forge.safe".to_owned()), "{ids:?}");
    let answer = run(
        &client,
        "async () => (await callTool('deep::forge.safe', {})).tool",
    )
    .await;
    assert_eq!(answer, "forge.safe");

    client.cancel().await.expect("client stops");
    finish(vec![near, middle, leaf]).await;
}

/// Snippets, prompts and resources of the second Labby under their own names.
#[tokio::test(flavor = "multi_thread")]
async fn snippets_prompts_and_resources_behind_a_link_are_found_and_used() {
    let leaf = start(code_mode() + &fixture("tracker")).await;
    let snippets = leaf.root().join("labby-home/snippets");
    std::fs::create_dir_all(&snippets).expect("snippets folder");
    std::fs::write(
        snippets.join("page-parts.md"),
        r#"---
name: page-parts
description: Lists the page parts of a screen
tags: [pages]
---

```js
async (input) => {
  const answer = await callTool("tracker::forge.safe", { query: input.part });
  return { part: answer.arguments.query };
}
```
"#,
    )
    .expect("snippet");
    let near = start(code_mode() + &link("main", &leaf.connection().base_url, "")).await;
    let direct = connect(&leaf).await;
    let client = connect(&near).await;

    let search = "async () => await codemode.search({ query: 'page parts', limit: 20 })";
    let found = run(&direct, search).await.to_string();
    assert!(found.contains("page-parts"), "on the second Labby: {found}");
    let found = run(&client, search).await.to_string();
    assert!(found.contains("page-parts"), "{found}");
    let answer = run(
        &client,
        "async () => await codemode.run('page-parts', { part: 'header' })",
    )
    .await;
    assert_eq!(answer, json!({ "part": "header" }));
    let error = failure(&client, "async () => await codemode.run('page-partz', {})").await;
    assert!(error.contains("not_found"), "{error}");

    let answer = run(
        &client,
        "async () => { const prompt = await codemode.getPrompt('tracker/fixture.prompt'); const { resources } = await codemode.listResources('tracker'); const status = resources.find((entry) => entry.uri.endsWith('fixture://status')); return { prompt, status: await codemode.readResource(status.uri) }; }",
    )
    .await
    .to_string();
    assert!(answer.contains("fixture prompt result"), "{answer}");
    assert!(answer.contains("fixture-ready"), "{answer}");
    let ids = search_ids(&client, "fixture prompt").await;
    assert!(
        ids.contains(&"prompt::tracker::fixture.prompt".to_owned()),
        "{ids:?}"
    );

    direct.cancel().await.expect("client stops");
    client.cancel().await.expect("client stops");
    finish(vec![near, leaf]).await;
}

/// A widget from behind the link is shown, readable, and can call its server.
#[tokio::test(flavor = "multi_thread")]
async fn an_app_behind_a_link_opens_and_calls_back() {
    let app = fixture("tracker") + "[upstream.env]\nFIXTURE_APP = \"1\"\n";
    let leaf = start(code_mode() + &app).await;
    let near = start(code_mode() + &link("main", &leaf.connection().base_url, "")).await;
    let client = connect(&near).await;

    let opened = call(
        &client,
        "codemode",
        json!({ "code": "async () => await callTool('tracker::board.open', { id: 1 })" }),
    )
    .await;
    let meta = serde_json::to_value(&opened.meta).expect("meta");
    let uri = meta["ui"]["resourceUri"]
        .as_str()
        .unwrap_or_else(|| panic!("no widget: {opened:?}"))
        .to_owned();
    let page = client
        .read_resource(ReadResourceRequestParams::new(uri.clone()))
        .await
        .unwrap_or_else(|error| panic!("{uri}: {error}"));
    let ResourceContents::TextResourceContents { text, .. } = &page.contents[0] else {
        panic!("a page: {page:?}");
    };
    assert_eq!(text, "<p>fixture board</p>");
    // A Labby lists tools with a widget itself, also with Code Mode on. Search
    // shows them once, under their own name.
    let ids = search_ids(&client, "open the fixture board app").await;
    assert!(ids.contains(&"tracker::board.open".to_owned()), "{ids:?}");
    assert!(!ids.contains(&"main::board.open".to_owned()), "{ids:?}");
    let refreshed = call(&client, "board.refresh", json!({ "id": 1 })).await;
    assert_ne!(refreshed.is_error, Some(true), "{refreshed:?}");

    client.cancel().await.expect("client stops");
    finish(vec![near, leaf]).await;
}

/// Two Labbys with an upstream each and a link to the other. EDIT changes the
/// link.
async fn linked_both_ways(edit: impl Fn(String) -> String) -> (LiveLabbyGuard, LiveLabbyGuard) {
    let port = || {
        std::net::TcpListener::bind("127.0.0.1:0")
            .and_then(|socket| socket.local_addr())
            .expect("a free port")
            .port()
    };
    let (left_port, right_port) = (port(), port());
    let to = |name: &str, port: u16| edit(link(name, &format!("http://127.0.0.1:{port}"), ""));
    let left = builder(code_mode() + &fixture("tracker") + &to("right", right_port))
        .port(left_port)
        .start()
        .await
        .expect("left starts");
    let right = builder(code_mode() + &fixture("notes") + &to("left", left_port))
        .port(right_port)
        .start()
        .await
        .expect("right starts");
    (left, right)
}

/// Two Labbys linked to each other list each other's tools, once, and quickly.
#[tokio::test(flavor = "multi_thread")]
async fn two_labbys_linked_to_each_other_do_not_loop() {
    // Prompts and resources stay off: this is about tools.
    let (left, right) = linked_both_ways(|link| link.replace("= true", "= false")).await;
    let (on_left, on_right) = (connect(&left).await, connect(&right).await);

    let started = std::time::Instant::now();
    let mut seen = Vec::new();
    // The first Labby started before the second was there to connect to.
    for _ in 0..30 {
        seen = search_ids(&on_left, "safe primitive forge tool").await;
        if seen.contains(&"notes::forge.safe".to_owned()) {
            break;
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
    let safe = |ids: &[String]| {
        let mut ids = ids
            .iter()
            .filter(|id| id.ends_with("::forge.safe"))
            .cloned()
            .collect::<Vec<_>>();
        ids.sort();
        ids
    };
    assert_eq!(
        safe(&seen),
        ["notes::forge.safe", "tracker::forge.safe"],
        "after {:?}",
        started.elapsed()
    );
    let seen = search_ids(&on_right, "safe primitive forge tool").await;
    assert_eq!(safe(&seen), ["notes::forge.safe", "tracker::forge.safe"]);
    let answer = run(
        &on_right,
        "async () => (await callTool('tracker::forge.safe', {})).tool",
    )
    .await;
    assert_eq!(answer, "forge.safe");

    // Two snippets that run each other end too.
    for (labby, name, other) in [(&left, "ping", "pong"), (&right, "pong", "ping")] {
        let snippets = labby.root().join("labby-home/snippets");
        std::fs::create_dir_all(&snippets).expect("snippets folder");
        std::fs::write(
            snippets.join(format!("{name}.md")),
            format!("---\nname: {name}\ndescription: Runs {other}\n---\n\n```js\nasync () => await codemode.run('{other}', {{}})\n```\n"),
        )
        .expect("snippet");
    }
    for (client, name) in [(&on_left, "pong"), (&on_right, "ping")] {
        let mut seen = Vec::new();
        for _ in 0..60 {
            seen = search_ids(client, name).await;
            if seen.iter().any(|id| id.contains(name)) {
                break;
            }
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
        assert!(seen.iter().any(|id| id.contains(name)), "{seen:?}");
    }
    let started = std::time::Instant::now();
    let error = failure(&on_left, "async () => await codemode.run('ping', {})").await;
    assert!(error.contains("check them for a loop"), "{error}");
    assert!(started.elapsed() < Duration::from_secs(25), "{error}");

    on_left.cancel().await.expect("client stops");
    on_right.cancel().await.expect("client stops");
    finish(vec![left, right]).await;
}

/// Every list ends when each of two Labbys asks the other for it, and no row
/// comes back to the Labby it started from.
#[tokio::test(flavor = "multi_thread")]
async fn two_labbys_linked_to_each_other_answer_every_list() {
    let (left, right) = linked_both_ways(|link| link + "proxy_skills = true\n").await;
    let (on_left, on_right) = (connect(&left).await, connect(&right).await);
    let list = |client: &Client, method: &str| {
        let (peer, method) = (client.peer().clone(), method.to_owned());
        async move {
            let started = std::time::Instant::now();
            let (mut rows, mut params) = (String::new(), json!({}));
            loop {
                let request = CustomRequest::new(method.clone(), Some(params));
                let page = match peer
                    .send_request(ClientRequest::CustomRequest(request))
                    .await
                {
                    Ok(page) => serde_json::to_value(&page).expect("rows"),
                    Err(error) => json!(format!("failed: {error}")),
                };
                rows += &page.to_string();
                match page["nextCursor"].as_str() {
                    Some(next) => params = json!({ "cursor": next }),
                    None => break,
                }
            }
            (started.elapsed(), rows)
        }
    };
    let mut problems = Vec::new();
    // Both at once, before either knows anything of the other.
    let first = tokio::join!(
        list(&on_left, "skills/list"),
        list(&on_right, "skills/list")
    );
    for (took, rows) in [first.0, first.1] {
        if took > Duration::from_secs(4) || rows.contains("failed: ") {
            problems.push(format!("first skills/list: {took:?}, {} bytes", rows.len()));
        }
    }
    // The first Labby started before the second was there to connect to.
    for _ in 0..60 {
        let ids = search_ids(&on_left, "safe primitive forge tool").await;
        if ids.contains(&"notes::forge.safe".to_owned()) {
            break;
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }

    // Each round takes what the round before left in the caches.
    for round in 0..4 {
        for (client, own, link, theirs, back) in [
            (&on_left, "tracker", "right", "notes", "left"),
            (&on_right, "notes", "left", "tracker", "right"),
        ] {
            for method in [
                "prompts/list",
                "resources/list",
                "resources/templates/list",
                "skills/list",
            ] {
                let (took, rows) = list(client, method).await;
                let through = |name: &str| {
                    rows.contains(&format!("{link}/{name}/"))
                        || rows.contains(&format!("upstream/{link}/lab://upstream/{name}/"))
                };
                let missing = round > 0
                    && matches!(method, "prompts/list" | "resources/list")
                    && !(rows.contains(&format!("{own}/")) && through(theirs));
                if took > Duration::from_secs(4) || missing || through(back) {
                    problems.push(format!(
                        "round {round}, {method} on the Labby with {own}: {took:?}, missing {missing}, back {}, {} bytes",
                        through(back),
                        rows.len()
                    ));
                }
            }
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
    assert!(problems.is_empty(), "{problems:#?}");

    on_left.cancel().await.expect("client stops");
    on_right.cancel().await.expect("client stops");
    finish(vec![left, right]).await;
}

/// With the second Labby gone, the first keeps working and says why.
#[tokio::test(flavor = "multi_thread")]
async fn a_linked_labby_that_goes_away_holds_nothing_up() {
    let leaf = start(code_mode() + &fixture("tracker")).await;
    let near =
        start(code_mode() + &fixture("notes") + &link("main", &leaf.connection().base_url, ""))
            .await;
    let client = connect(&near).await;
    let ids = search_ids(&client, "forge").await;
    assert!(ids.contains(&"tracker::forge.safe".to_owned()), "{ids:?}");
    finish(vec![leaf]).await;

    let started = std::time::Instant::now();
    let answer = run(
        &client,
        "async () => (await callTool('notes::forge.safe', {})).tool",
    )
    .await;
    assert_eq!(answer, "forge.safe");
    let ids = search_ids(&client, "forge").await;
    assert!(ids.contains(&"notes::forge.safe".to_owned()), "{ids:?}");
    let error = failure(
        &client,
        "async () => await callTool('tracker::forge.safe', {})",
    )
    .await;
    assert!(error.contains("linked Labby `main`"), "{error}");
    assert!(
        started.elapsed() < Duration::from_secs(30),
        "{:?}",
        started.elapsed()
    );

    client.cancel().await.expect("client stops");
    finish(vec![near]).await;
}

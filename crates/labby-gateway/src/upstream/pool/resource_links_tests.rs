//! A URI in an upstream's answer is one `resources/read` accepts.

#![allow(clippy::panic)]

use std::collections::HashMap;
use std::sync::Arc;

use labby_runtime::gateway_config::UpstreamConfig;
use rmcp::model::{
    CallToolRequestParams, CallToolResponse, CallToolResult, ContentBlock, ErrorData,
    GetPromptRequestParams, GetPromptResponse, GetPromptResult, JsonObject, Prompt, PromptMessage,
    ReadResourceRequestParams, ReadResourceResponse, ReadResourceResult, Resource,
    ResourceContents, Role, ServerCapabilities, ServerConfig,
};
use rmcp::service::RequestContext;
use rmcp::{RoleServer, ServerHandler};
use serde_json::{Value, json};

use super::super::UpstreamPool;
use super::super::helpers::{
    estimate_prompt_result_size, estimate_response_size, max_response_bytes,
};
use super::super::testsupport::{
    catalog_pool_with_server, move_connection_to_subject_cache_with_tools,
    named_test_upstream_config, test_tool,
};
use crate::upstream::types::ToolExposurePolicy;

const UPSTREAM: &str = "notes";
const ALICE: &str = "alice";

/// Names resources in tool results and prompts, and serves each by the URI it
/// named.
#[derive(Clone)]
struct LinkingServer {
    capabilities: ServerCapabilities,
    uris: Vec<&'static str>,
    filler: usize,
    /// The arguments of each call and prompt it got.
    received: Arc<std::sync::Mutex<Vec<Value>>>,
}

impl LinkingServer {
    fn new(uris: &[&'static str]) -> Self {
        Self {
            capabilities: ServerCapabilities::builder()
                .enable_tools()
                .enable_prompts()
                .enable_resources()
                .build(),
            uris: uris.to_vec(),
            filler: 0,
            received: Arc::default(),
        }
    }

    /// A server whose tool result and prompt are both within `spare` bytes of
    /// the response limit, as it sends them.
    fn near_the_limit(uris: &[&'static str], spare: usize) -> [Self; 2] {
        let server = Self::new(uris);
        let limit = max_response_bytes() - spare;
        let tool = limit - estimate_response_size(&server.tool_answer());
        let prompt = limit - estimate_prompt_result_size(&server.prompt_answer());
        [tool, prompt].map(|filler| Self {
            filler,
            ..server.clone()
        })
    }

    fn receive(&self, arguments: Option<JsonObject>) {
        self.received.lock().unwrap().push(json!(arguments));
    }

    fn tool_answer(&self) -> CallToolResult {
        let mut content = self.blocks();
        content.push(ContentBlock::text(self.uris[0]));
        content.push(ContentBlock::text("x".repeat(self.filler)));
        let mut result = CallToolResult::success(content);
        result.structured_content = Some(json!({"uri": self.uris[0]}));
        result
    }

    fn prompt_answer(&self) -> GetPromptResult {
        let mut content = self.blocks();
        content.push(ContentBlock::text("x".repeat(self.filler)));
        GetPromptResult::new(
            content
                .into_iter()
                .map(|block| PromptMessage::new(Role::User, block))
                .collect(),
        )
    }

    fn blocks(&self) -> Vec<ContentBlock> {
        self.uris
            .iter()
            .flat_map(|uri| {
                [
                    ContentBlock::ResourceLink(Resource::new(*uri, "link")),
                    ContentBlock::resource(ResourceContents::text("body", *uri)),
                ]
            })
            .collect()
    }
}

impl ServerHandler for LinkingServer {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(self.capabilities.clone())
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        _: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        self.receive(request.arguments);
        Ok(self.tool_answer().into())
    }

    async fn get_prompt(
        &self,
        request: GetPromptRequestParams,
        _: RequestContext<RoleServer>,
    ) -> Result<GetPromptResponse, ErrorData> {
        self.receive(request.arguments);
        Ok(self.prompt_answer().into())
    }

    async fn read_resource(
        &self,
        request: ReadResourceRequestParams,
        _: RequestContext<RoleServer>,
    ) -> Result<ReadResourceResponse, ErrorData> {
        if !self.uris.contains(&request.uri.as_str()) {
            return Err(ErrorData::invalid_params("unknown resource", None));
        }
        Ok(ReadResourceResult::new(vec![ResourceContents::text("body", request.uri)]).into())
    }
}

/// The URI of every resource block in an answer, in order.
fn uris(answer: &impl serde::Serialize) -> Vec<String> {
    fn walk(value: &Value, found: &mut Vec<String>) {
        match value {
            Value::Array(items) => items.iter().for_each(|item| walk(item, found)),
            Value::Object(object) => match object.get("type").and_then(Value::as_str) {
                Some("resource_link") => {
                    found.push(object["uri"].as_str().unwrap().to_owned());
                }
                Some("resource") => {
                    found.push(object["resource"]["uri"].as_str().unwrap().to_owned());
                }
                _ => object.values().for_each(|value| walk(value, found)),
            },
            _ => {}
        }
    }
    let mut found = Vec::new();
    walk(&serde_json::to_value(answer).unwrap(), &mut found);
    found
}

fn config() -> UpstreamConfig {
    UpstreamConfig {
        proxy_resources: true,
        proxy_prompts: true,
        ..named_test_upstream_config(UPSTREAM)
    }
}

/// A pool whose UPSTREAM publishes the tool `look` and the prompt `greet`.
async fn pool(server: LinkingServer) -> Arc<UpstreamPool> {
    let pool = catalog_pool_with_server(UPSTREAM, server).await;
    let name: Arc<str> = Arc::from(UPSTREAM);
    let (tool_name, tool) = super::super::helpers::cached_upstream_tool(test_tool("look"), &name);
    pool.catalog_write().await.get_mut(UPSTREAM).unwrap().tools =
        HashMap::from([(tool_name, tool)]);
    pool
}

/// What a client sends after it got links from this upstream and others.
fn arguments() -> JsonObject {
    let link = "lab://upstream/notes/demo://item/1";
    let arguments = json!({
        "uri": link,
        "nested": [link, {"uri": "lab://upstream/notes/lab://upstream/notes/demo://item/1"}],
        "text": format!("see {link}"),
        "other": "lab://upstream/notes-2/demo://item/1",
        "listed": "lab://upstream/notes/https://example.com/a",
        "never prefixed": "lab://upstream/notes/ui://notes/board.html",
        "nor this": "lab://upstream/notes/a2ui://notes/board",
        "count": 1,
    });
    serde_json::from_value(arguments).unwrap()
}

fn look() -> CallToolRequestParams {
    CallToolRequestParams::new("look").with_arguments(arguments())
}

fn greet() -> GetPromptRequestParams {
    GetPromptRequestParams::new("greet").with_arguments(arguments())
}

/// Every pooled way to call the tool or get the prompt, by name.
async fn pooled_answers(
    pool: &UpstreamPool,
    config: &UpstreamConfig,
) -> Vec<(&'static str, Value)> {
    let once = pool
        .call_tool_once_classified(UPSTREAM, look(), None)
        .await
        .unwrap()
        .unwrap();
    let CallToolResponse::Complete(once) = once else {
        panic!("a finished call");
    };
    let classified = pool
        .call_tool_classified(UPSTREAM, look())
        .await
        .unwrap()
        .unwrap();
    let checked = pool
        .checked_call_tool(config, None, look(), |_| Ok(()))
        .await
        .unwrap_or_else(|_| panic!("the Code Mode call answers"))
        .result;
    let prompt = pool
        .get_prompt_typed(UPSTREAM, greet())
        .await
        .unwrap()
        .unwrap();
    vec![
        ("tools/call", serde_json::to_value(once).unwrap()),
        ("classified call", serde_json::to_value(classified).unwrap()),
        ("Code Mode call", serde_json::to_value(checked).unwrap()),
        ("prompts/get", serde_json::to_value(prompt).unwrap()),
    ]
}

#[tokio::test]
async fn links_in_pooled_answers_can_be_read_back() {
    // The second is what a Labby behind this one returns: only the outer
    // prefix is this hop's.
    let native = ["demo://item/1", "lab://upstream/leaf/demo://item/1"];
    let pool = pool(LinkingServer::new(&native)).await;
    for (way, answer) in pooled_answers(&pool, &config()).await {
        let links = uris(&answer);
        assert_eq!(
            links,
            [
                "lab://upstream/notes/demo://item/1",
                "lab://upstream/notes/demo://item/1",
                "lab://upstream/notes/lab://upstream/leaf/demo://item/1",
                "lab://upstream/notes/lab://upstream/leaf/demo://item/1",
            ],
            "{way}"
        );
        for link in links {
            let read = pool
                .read_upstream_resource(&link)
                .await
                .unwrap_or_else(|| panic!("{way}: {link} is known"))
                .unwrap();
            assert_eq!(
                serde_json::to_value(&read.contents).unwrap()[0]["uri"],
                json!(link),
                "{way}"
            );
        }
        if way != "prompts/get" {
            assert_eq!(answer["structuredContent"], json!({"uri": native[0]}));
            assert_eq!(
                answer["content"][4]["text"], native[0],
                "text is not parsed"
            );
        }
    }
}

#[tokio::test]
async fn links_in_subject_scoped_answers_can_be_read_back() {
    let pool = pool(LinkingServer::new(&["demo://item/1"])).await;
    move_connection_to_subject_cache_with_tools(&pool, UPSTREAM, ALICE, vec![test_tool("look")])
        .await;
    let config = config();
    pool.register_upstream_config_for_tests(&config);
    let once = pool
        .subject_scoped_call_tool_once_classified(&config, ALICE, look(), None)
        .await
        .unwrap();
    let CallToolResponse::Complete(once) = once else {
        panic!("a finished call");
    };
    let classified = pool
        .subject_scoped_call_tool_classified(&config, ALICE, look())
        .await
        .unwrap();
    let text = pool
        .subject_scoped_call_tool(&config, ALICE, look())
        .await
        .unwrap();
    let prompt = pool
        .subject_scoped_get_prompt_typed(&config, ALICE, greet())
        .await
        .unwrap();
    let link = "lab://upstream/notes/demo://item/1";
    for links in [uris(&once), uris(&classified), uris(&text), uris(&prompt)] {
        assert_eq!(links, [link, link]);
    }
    pool.subject_scoped_read_resource(&config, ALICE, link)
        .await
        .expect("the link opens");
}

/// Labby has nothing to add where the client opens the URI itself.
#[tokio::test]
async fn native_and_web_uris_stay_as_sent() {
    let native = [
        "ui://notes/board.html",
        "a2ui://notes/board",
        "https://example.com/a",
        "HTTP://example.com/b",
        "data:text/plain,hi",
    ];
    let pool = pool(LinkingServer::new(&native)).await;
    for (way, answer) in pooled_answers(&pool, &config()).await {
        let expected: Vec<_> = native.iter().flat_map(|uri| [*uri, *uri]).collect();
        assert_eq!(uris(&answer), expected, "{way}");
    }
}

/// A prefixed URI would promise a read that Labby refuses.
#[tokio::test]
async fn uris_labby_would_refuse_stay_as_sent() {
    let hidden = ["demo://public/1", "demo://private/1"];

    let pool = pool(LinkingServer::new(&hidden)).await;
    let patterns = vec!["demo://public/*".to_string()];
    pool.catalog_write()
        .await
        .get_mut(UPSTREAM)
        .unwrap()
        .resource_exposure_policy = ToolExposurePolicy::from_patterns(patterns.clone()).unwrap();
    let mut exposing = config();
    exposing.expose_resources = Some(patterns);
    for (way, answer) in pooled_answers(&pool, &exposing).await {
        let public = "lab://upstream/notes/demo://public/1";
        assert_eq!(
            uris(&answer),
            [public, public, hidden[1], hidden[1]],
            "{way}"
        );
    }

    pool.catalog_write()
        .await
        .get_mut(UPSTREAM)
        .unwrap()
        .proxy_resources = false;
    let mut off = config();
    off.proxy_resources = false;
    for (way, answer) in pooled_answers(&pool, &off).await {
        assert_eq!(uris(&answer)[0], hidden[0], "{way}: resources are off");
    }

    let mut tools_only = LinkingServer::new(&hidden);
    tools_only.capabilities.resources = None;
    let pool = self::pool(tools_only).await;
    for (way, answer) in pooled_answers(&pool, &config()).await {
        assert_eq!(uris(&answer)[0], hidden[0], "{way}: none declared");
    }
}

/// Calls bound to a published catalog do not share the other calls' code.
#[tokio::test]
async fn links_in_published_answers_are_rewritten() {
    let pool = pool(LinkingServer::new(&["demo://item/1"])).await;
    let generation = pool.published_tool_catalog().await.unwrap().generation();
    let CallToolResponse::Complete(result) = pool
        .call_published_tool_exact(UPSTREAM, "look", generation, look())
        .await
        .unwrap()
    else {
        panic!("a finished call");
    };
    let link = "lab://upstream/notes/demo://item/1";
    assert_eq!(uris(&result), [link, link]);

    pool.insert_prompt_routes_for_tests(UPSTREAM, vec![Prompt::new("greet", None::<String>, None)])
        .await;
    let generation = pool.published_prompt_catalog().await.unwrap().generation();
    let prompt = pool
        .get_published_prompt_exact(UPSTREAM, "greet", generation, greet())
        .await
        .unwrap();
    assert_eq!(uris(&prompt), [link, link]);
}

/// The response limit holds for what Labby returns, not for what it received.
#[tokio::test]
async fn the_response_limit_counts_the_prefixes() {
    // Ten links in two blocks each grow by 20 bytes or more a block.
    let [tool, prompt] = LinkingServer::near_the_limit(&["demo://item/1"; 10], 200);
    for (resources, fits) in [(false, true), (true, false)] {
        let mut config = config();
        config.proxy_resources = resources;

        let pool = pool(tool.clone()).await;
        pool.catalog_write()
            .await
            .get_mut(UPSTREAM)
            .unwrap()
            .proxy_resources = resources;
        let once = pool.call_tool_once_classified(UPSTREAM, look(), None).await;
        assert_eq!(once.unwrap().is_ok(), fits, "tools/call");
        let classified = pool.call_tool_classified(UPSTREAM, look()).await;
        assert_eq!(classified.unwrap().is_ok(), fits, "classified call");
        let checked = pool
            .checked_call_tool(&config, None, look(), |_| Ok(()))
            .await;
        assert_eq!(checked.is_ok(), fits, "Code Mode call");
        let generation = pool.published_tool_catalog().await.unwrap().generation();
        let exact = pool
            .call_published_tool_exact(UPSTREAM, "look", generation, look())
            .await;
        assert_eq!(exact.is_ok(), fits, "published call");

        move_connection_to_subject_cache_with_tools(
            &pool,
            UPSTREAM,
            ALICE,
            vec![test_tool("look")],
        )
        .await;
        pool.register_upstream_config_for_tests(&config);
        let once = pool
            .subject_scoped_call_tool_once_classified(&config, ALICE, look(), None)
            .await;
        assert_eq!(once.is_ok(), fits, "subject tools/call");
        let classified = pool
            .subject_scoped_call_tool_classified(&config, ALICE, look())
            .await;
        assert_eq!(classified.is_ok(), fits, "subject classified call");
        let text = pool.subject_scoped_call_tool(&config, ALICE, look()).await;
        assert_eq!(text.is_ok(), fits, "subject call");

        let pool = self::pool(prompt.clone()).await;
        pool.catalog_write()
            .await
            .get_mut(UPSTREAM)
            .unwrap()
            .proxy_resources = resources;
        let typed = pool.get_prompt_typed(UPSTREAM, greet()).await;
        assert_eq!(typed.unwrap().is_ok(), fits, "prompts/get");
        move_connection_to_subject_cache_with_tools(
            &pool,
            UPSTREAM,
            ALICE,
            vec![test_tool("look")],
        )
        .await;
        pool.register_upstream_config_for_tests(&config);
        let typed = pool
            .subject_scoped_get_prompt_typed(&config, ALICE, greet())
            .await;
        assert_eq!(typed.is_ok(), fits, "subject prompts/get");
    }
}

/// A link from one of an upstream's tools works as input for another.
#[tokio::test]
async fn an_upstream_gets_its_own_uris_back_in_arguments() {
    let server = LinkingServer::new(&["demo://item/1"]);
    let received = || std::mem::take(&mut *server.received.lock().unwrap());
    let native = json!({
        "uri": "demo://item/1",
        "nested": ["demo://item/1", {"uri": "lab://upstream/notes/demo://item/1"}],
        "text": "see lab://upstream/notes/demo://item/1",
        "other": "lab://upstream/notes-2/demo://item/1",
        "listed": "https://example.com/a",
        "never prefixed": "lab://upstream/notes/ui://notes/board.html",
        "nor this": "lab://upstream/notes/a2ui://notes/board",
        "count": 1,
    });
    let pool = pool(server.clone()).await;
    pooled_answers(&pool, &config()).await;
    assert_eq!(received(), vec![native.clone(); 4], "pooled");

    let generation = pool.published_tool_catalog().await.unwrap().generation();
    pool.call_published_tool_exact(UPSTREAM, "look", generation, look())
        .await
        .unwrap();
    pool.insert_prompt_routes_for_tests(UPSTREAM, vec![Prompt::new("greet", None::<String>, None)])
        .await;
    let generation = pool.published_prompt_catalog().await.unwrap().generation();
    pool.get_published_prompt_exact(UPSTREAM, "greet", generation, greet())
        .await
        .unwrap();
    assert_eq!(received(), vec![native.clone(); 2], "published");

    // With its resources off, Labby never gave out such a URI.
    pool.catalog_write()
        .await
        .get_mut(UPSTREAM)
        .unwrap()
        .proxy_resources = false;
    pool.call_tool_classified(UPSTREAM, look())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(received(), [json!(arguments())], "resources are off");

    move_connection_to_subject_cache_with_tools(&pool, UPSTREAM, ALICE, vec![test_tool("look")])
        .await;
    let config = config();
    pool.register_upstream_config_for_tests(&config);
    pool.subject_scoped_call_tool_once_classified(&config, ALICE, look(), None)
        .await
        .unwrap();
    pool.subject_scoped_call_tool_classified(&config, ALICE, look())
        .await
        .unwrap();
    pool.subject_scoped_call_tool(&config, ALICE, look())
        .await
        .unwrap();
    pool.subject_scoped_get_prompt_typed(&config, ALICE, greet())
        .await
        .unwrap();
    assert_eq!(received(), vec![native; 4], "per subject");
}

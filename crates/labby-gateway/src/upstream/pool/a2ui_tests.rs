use std::collections::HashMap;
use std::sync::Arc;

use rmcp::model::{
    ErrorData, ReadResourceRequestParams, ReadResourceResponse, ReadResourceResult,
    ServerCapabilities, ServerConfig,
};
use rmcp::service::RequestContext;
use rmcp::{RoleServer, ServerHandler};

use super::super::entries::healthy_in_process_entry;
use super::super::testsupport::{catalog_pool_with_server, test_upstream_tool};
use super::super::tools::mcp_tool_resource_bindings;
use super::super::{MAX_UPSTREAM_TOOLS, UpstreamPool};
use super::*;

fn meta(value: Value) -> MetaObject {
    serde_json::from_value(value).unwrap()
}

fn tool(name: &str, metadata: Value) -> Tool {
    let mut tool = test_upstream_tool(&Arc::from("cards"), name).tool;
    tool.meta = Some(meta(metadata));
    tool
}

fn settings(value: Value) -> JsonObject {
    value.as_object().unwrap().clone()
}

#[test]
fn reserved_and_surface_only_tools_are_kept_from_models() {
    let surface_only = [
        tool("a2ui_action", json!({})),
        tool(
            "server::a2ui_error",
            json!({ "org.a2ui/ui": { "visibility": ["model"] } }),
        ),
        tool(
            "next_page",
            json!({ "org.a2ui/ui": { "visibility": ["app"] } }),
        ),
        tool(
            "next_page",
            json!({ "org.a2ui/ui": {}, "ui": { "visibility": ["app"] } }),
        ),
    ];
    for tool in surface_only {
        assert!(is_surface_only_tool(&tool), "{tool:?}");
    }
    let for_models = [
        tool(
            "recipe",
            json!({ "org.a2ui/ui": { "resourceUri": "a2ui://cards/recipe" } }),
        ),
        tool(
            "recipe",
            json!({ "org.a2ui/ui": { "visibility": ["model", "app"] } }),
        ),
        // A2UI's own list wins over the one of MCP Apps.
        tool(
            "recipe",
            json!({ "org.a2ui/ui": { "visibility": ["model"] }, "ui": { "visibility": ["app"] } }),
        ),
        // Without A2UI metadata the rules of MCP Apps decide.
        tool("widget_call", json!({ "ui": { "visibility": ["app"] } })),
    ];
    for tool in for_models {
        assert!(!is_surface_only_tool(&tool), "{tool:?}");
    }
}

#[test]
fn a_tool_is_bound_to_each_layout_it_names() {
    let list = tool(
        "recipe",
        json!({ "org.a2ui/ui": { "resourceUri": ["a2ui://cards/a", "https://x", "a2ui://lab/b", "", 3, "a2ui://cards/c"] } }),
    );
    assert_eq!(
        mcp_tool_resource_bindings(&list).collect::<Vec<_>>(),
        ["a2ui://cards/a", "a2ui://cards/c"]
    );
    let legacy = tool(
        "recipe",
        json!({ "ui": { "resourceUri": "a2ui://cards/a" } }),
    );
    assert_eq!(mcp_tool_resource_bindings(&legacy).count(), 1);
}

#[test]
fn the_result_decides_over_the_tool_which_layout_is_drawn() {
    let tool = tool(
        "recipe",
        json!({ "org.a2ui/ui": { "resourceUri": "a2ui://cards/default", "structuredContentSurfaceId": "main" } }),
    );
    let drawn = |result: Value| captured_surface(Some("weather"), &result, Some(&tool));

    let default = drawn(json!({ "content": [], "structuredContent": { "n": 1 } })).unwrap();
    assert_eq!(default.layouts, ["a2ui://cards/default"]);
    assert_eq!(default.data, Some(json!({ "n": 1 })));
    assert_eq!(default.data_surface.as_deref(), Some("main"));

    let own = drawn(json!({ "_meta": { "org.a2ui/ui": {
        "resourceUri": ["a2ui://cards/one", "a2ui://cards/one"], "structuredContentSurfaceId": "other"
    } } }))
    .unwrap();
    assert_eq!(own.layouts, ["a2ui://cards/one"]);
    assert_eq!(own.data_surface.as_deref(), Some("other"));

    // An empty list turns the tool's layout off.
    assert_eq!(
        drawn(json!({ "_meta": { "org.a2ui/ui": { "resourceUri": [] } } })),
        None
    );
}

#[test]
fn a_layout_under_the_older_key_counts_unless_the_new_one_speaks() {
    let bound = |value: Value| {
        let meta = meta(value);
        layout_uris(&meta).map(str::to_owned).collect::<Vec<_>>()
    };
    assert_eq!(
        bound(json!({ "ui": { "resourceUri": "a2ui://old" } })),
        ["a2ui://old"]
    );
    assert_eq!(
        bound(json!({
            "ui": { "resourceUri": "a2ui://old" },
            A2UI_EXTENSION_ID: { "resourceUri": "a2ui://new" },
        })),
        ["a2ui://new"]
    );
    for silent in [
        json!({ "resourceUri": [] }),
        json!({ "resourceUri": "a2ui://new", "mimeType": "text/html" }),
    ] {
        let found = bound(json!({
            "ui": { "resourceUri": "a2ui://old" },
            A2UI_EXTENSION_ID: silent,
        }));
        assert!(found.is_empty(), "{found:?}");
    }
    assert_eq!(
        bound(json!({ "ui": { "resourceUri": "ui://app" } })).len(),
        0
    );
    // An MCP App on the result leaves the tool's own layout as it is.
    let tool = tool(
        "t",
        json!({ A2UI_EXTENSION_ID: { "resourceUri": "a2ui://new" } }),
    );
    let result = json!({ "content": [], "_meta": { "ui": { "resourceUri": "ui://app" } } });
    let surface = captured_surface(Some("weather"), &result, Some(&tool)).unwrap();
    assert_eq!(surface.layouts, ["a2ui://new"]);
}

#[test]
fn messages_come_from_metadata_first_then_from_embedded_resources() {
    let block = |id: i32, audience: Value| {
        json!({
            "type": "resource",
            "annotations": audience,
            "resource": {
                "uri": "a2ui://x",
                "mimeType": "Application/A2UI+json; charset=utf-8",
                "text": format!("[{{\"id\":{id}}}]")
            }
        })
    };
    let surface = captured_surface(Some("weather"), 
        &json!({
            "_meta": { "org.a2ui/ui": { "messages": [{ "id": 1 }] } },
            "content": [
                { "type": "text", "text": "[{\"id\":9}]" },
                block(2, json!({})),
                block(3, json!({ "audience": ["assistant"] })),
                block(4, json!({ "audience": ["user"] })),
                { "type": "resource", "resource": { "uri": "x", "mimeType": A2UI_MIME, "text": "not json" } },
            ]
        }),
        None,
    )
    .unwrap();
    assert_eq!(
        surface.messages,
        [json!({ "id": 1 }), json!({ "id": 2 }), json!({ "id": 4 })]
    );
    assert_eq!(
        captured_surface(Some("weather"), &json!({ "content": [] }), None),
        None
    );
}

#[test]
fn an_untrusted_surface_arrives_as_plain_json() {
    let mut result: CallToolResult = serde_json::from_value(json!({
        "content": [
            { "type": "text", "text": "Two eggs" },
            { "type": "resource", "resource": { "uri": "a2ui://x", "mimeType": A2UI_MIME, "text": "[]" } },
            { "type": "resource_link", "name": "l", "uri": "a2ui://y", "mimeType": A2UI_MIME },
        ],
        "_meta": { "org.a2ui/ui": { "messages": [{}] }, "other": 1 }
    }))
    .unwrap();
    withhold_surfaces(&mut result);
    let result = serde_json::to_value(&result).unwrap();
    assert_eq!(
        result["_meta"],
        json!({ "org.a2ui/ui": { "resourceUri": [] }, "other": 1 })
    );
    assert_eq!(
        result["content"][1]["resource"]["mimeType"],
        "application/json"
    );
    assert_eq!(result["content"][1]["resource"]["text"], "[]");
    assert_eq!(result["content"][2]["mimeType"], "application/json");
    assert_eq!(captured_surface(Some("weather"), &result, None), None);
}

/// Another server's layout would be drawn with this one's data.
#[test]
fn an_untrusted_result_names_no_layout_under_the_older_key() {
    const WIDGET: &str = "ui://cards/widget";
    for (named, kept) in [
        (json!(LAYOUT), json!({})),
        (json!([LAYOUT]), json!({})),
        (json!([LAYOUT, WIDGET]), json!({ "resourceUri": [WIDGET] })),
        (json!(WIDGET), json!({ "resourceUri": WIDGET })),
    ] {
        let mut result: CallToolResult = serde_json::from_value(json!({
            "content": [], "structuredContent": { "n": 1 },
            "_meta": { "ui": { "resourceUri": named } },
        }))
        .unwrap();
        withhold_surfaces(&mut result);
        assert_eq!(json!(result.meta), json!({ "ui": kept }), "{named}");
    }
}

#[test]
fn an_untrusted_tool_keeps_only_who_may_call_it() {
    let app = json!(["app"]);
    for (listed, kept) in [
        (
            json!({ A2UI_EXTENSION_ID: { "resourceUri": LAYOUT, "visibility": app,
                "structuredContentSurfaceId": "main" } }),
            json!({ A2UI_EXTENSION_ID: { "visibility": app } }),
        ),
        (
            json!({ A2UI_EXTENSION_ID: { "structuredContentSurfaceId": "main" }, "other": 1 }),
            json!({ "other": 1 }),
        ),
        (
            json!({ "ui": { "resourceUri": LAYOUT, "visibility": app } }),
            json!({ "ui": { "visibility": app } }),
        ),
        (
            json!({ "ui": { "resourceUri": "ui://cards/widget" } }),
            json!({ "ui": { "resourceUri": "ui://cards/widget" } }),
        ),
    ] {
        let mut tool = tool("draw", listed.clone());
        withhold_tool_surfaces(&mut tool);
        assert_eq!(json!(tool.meta), kept, "{listed}");
    }
}

#[test]
fn catalogs_of_all_servers_are_advertised_together() {
    let server = |ids: &[&str], inline: bool| {
        settings(
            json!({ "agentCapabilities": { "1.0": { "supportedCatalogIds": ids, "acceptsInlineCatalogs": inline } } }),
        )
    };
    let own = ["basic".to_owned()];
    let (one, two) = (server(&["basic", "one"], true), server(&["two"], true));

    assert_eq!(
        Value::Object(advertised_settings(Some(&own), [&one, &two]).unwrap()),
        json!({ "agentCapabilities": { "1.0": {
            "supportedCatalogIds": ["basic", "one", "two"], "acceptsInlineCatalogs": false
        } } })
    );
    let upstreams_only = advertised_settings(None, [&one, &two]).unwrap();
    assert_eq!(
        upstreams_only["agentCapabilities"]["1.0"]["acceptsInlineCatalogs"],
        true
    );
    // A server that lists no catalogs still has the extension.
    assert_eq!(
        advertised_settings(None, [&JsonObject::new()]),
        Some(JsonObject::new())
    );
    assert_eq!(advertised_settings(None, []), None);
}

#[test]
fn large_inline_catalogs_do_not_take_the_catalog_ids_with_them() {
    let inline = json!([{ "catalogId": "mine", "description": "x".repeat(super::super::extensions::MAX_PASSTHROUGH_SETTINGS_BYTES) }]);
    let client = settings(json!({ "rendererCapabilities": { "1.0": {
        "supportedCatalogIds": ["basic"], "inlineCatalogs": inline
    } } }));
    let kept =
        bounded_passthrough_map(Some([(A2UI_EXTENSION_ID.to_owned(), client)].into())).unwrap();
    assert_eq!(
        kept[A2UI_EXTENSION_ID]["rendererCapabilities"]["1.0"],
        json!({ "supportedCatalogIds": ["basic", "mine"] })
    );

    let small = settings(json!({ "rendererCapabilities": { "1.0": { "inlineCatalogs": [{}] } } }));
    let kept =
        bounded_passthrough_map(Some([(A2UI_EXTENSION_ID.to_owned(), small.clone())].into()))
            .unwrap();
    assert_eq!(kept[A2UI_EXTENSION_ID], small);
}

#[test]
fn a_client_that_names_its_catalogs_only_inline_still_says_which_it_draws() {
    let limit = super::super::extensions::MAX_PASSTHROUGH_SETTINGS_BYTES;
    let bounded = |version: Value| {
        let client = settings(json!({ "rendererCapabilities": { "1.0": version } }));
        bounded_passthrough_map(Some([(A2UI_EXTENSION_ID.to_owned(), client)].into())).unwrap()
            [A2UI_EXTENSION_ID]["rendererCapabilities"]["1.0"]
            .clone()
    };
    let text = "x".repeat(limit);
    assert_eq!(
        bounded(json!({ "inlineCatalogs": [
            { "catalogId": "mine", "description": text },
            { "catalogId": "mine" }, { "catalogId": 7 }, {}, { "catalogId": "other" }
        ] })),
        json!({ "supportedCatalogIds": ["mine", "other"] })
    );

    // More ids than fit: as many as do, and the settings still pass.
    let many: Vec<Value> = (0..2_000)
        .map(|id| json!({ "catalogId": format!("catalog-{id}") }))
        .collect();
    let kept = bounded(json!({ "supportedCatalogIds": ["basic"], "inlineCatalogs": many }));
    let ids = kept["supportedCatalogIds"].as_array().unwrap();
    assert_eq!(ids[..2], [json!("basic"), json!("catalog-0")]);
    assert!(ids.len() > 200, "{}", ids.len());
}

const LAYOUT: &str = "a2ui://layouts/recipe";

struct LayoutServer;
impl ServerHandler for LayoutServer {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_resources().build())
    }
    async fn read_resource(
        &self,
        params: ReadResourceRequestParams,
        _: RequestContext<RoleServer>,
    ) -> Result<ReadResourceResponse, ErrorData> {
        Ok(ReadResourceResult::new(vec![
            ResourceContents::text("[]", params.uri).with_mime_type(A2UI_MIME),
        ])
        .into())
    }
}

async fn set_tools(pool: &UpstreamPool, tools: Vec<Tool>, trusted: bool) {
    let name = Arc::<str>::from("cards");
    let tools = tools
        .into_iter()
        .map(|tool| {
            let mut upstream = test_upstream_tool(&name, &tool.name);
            upstream.tool = tool;
            (upstream.tool.name.to_string(), upstream)
        })
        .collect::<HashMap<_, _>>();
    let mut entry = healthy_in_process_entry(name, tools);
    entry.proxy_apps = trusted;
    pool.catalog_write().await.insert("cards".into(), entry);
}

#[tokio::test]
async fn a_layout_is_read_from_the_server_whose_tool_names_it() {
    let pool = catalog_pool_with_server("cards", LayoutServer).await;
    let recipe = || {
        tool(
            "recipe",
            json!({ "org.a2ui/ui": { "resourceUri": [LAYOUT] } }),
        )
    };
    set_tools(&pool, vec![recipe()], true).await;

    let read = pool
        .read_upstream_ui_resource(LAYOUT)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        serde_json::to_value(&read.contents).unwrap(),
        json!([{ "uri": LAYOUT, "mimeType": A2UI_MIME, "text": "[]" }])
    );
    // A layout that only a result names is found by its host.
    assert!(
        pool.read_upstream_ui_resource("a2ui://cards/other")
            .await
            .is_some()
    );
    assert!(
        pool.read_upstream_ui_resource("a2ui://nobody/other")
            .await
            .is_none()
    );

    // Two servers claim the layout and its host names neither.
    let mut rival = healthy_in_process_entry(Arc::from("rival"), HashMap::new());
    rival.resource_uris.push(LAYOUT.into());
    pool.catalog_write().await.insert("rival".into(), rival);
    assert!(pool.read_upstream_ui_resource(LAYOUT).await.is_none());
    pool.catalog_write().await.remove("rival");

    set_tools(&pool, vec![recipe()], false).await;
    assert!(pool.read_upstream_ui_resource(LAYOUT).await.is_none());
}

#[tokio::test]
async fn hosts_get_a_trusted_servers_layout_and_surface_tools() {
    let pool = UpstreamPool::new();
    let tools = || {
        vec![
            tool(
                "recipe",
                json!({ "org.a2ui/ui": { "resourceUri": LAYOUT } }),
            ),
            tool(
                "a2ui_action",
                json!({ "org.a2ui/ui": { "visibility": ["app"] } }),
            ),
            tool("plain", json!({})),
        ]
    };
    let listed = async |trusted| {
        set_tools(&pool, tools(), trusted).await;
        let mut names = pool
            .cached_mcp_app_tools_allowed(None, &[], None, MAX_UPSTREAM_TOOLS)
            .await
            .into_iter()
            .map(|tool| tool.tool.name.to_string())
            .collect::<Vec<_>>();
        names.sort();
        names
    };
    assert_eq!(listed(true).await, ["a2ui_action", "recipe"]);
    assert_eq!(listed(false).await.len(), 0);
}

fn drawn_result() -> JsonObject {
    settings(json!({
        "content": [
            { "type": "text", "text": "A card" },
            { "type": "resource", "resource": {
                "uri": "a2ui://cards/now", "mimeType": A2UI_MIME, "text": "[]" } },
            { "type": "resource_link", "uri": "a2ui://cards/more", "name": "more",
                "mimeType": A2UI_MIME },
        ],
        "_meta": {
            A2UI_EXTENSION_ID: { "messages": [{}] },
            "ui": { "resourceUri": LAYOUT, "visibility": ["app"] },
            "other": 1,
        },
    }))
}

fn assert_withheld(result: &JsonObject) {
    assert_eq!(
        result["_meta"],
        json!({
            A2UI_EXTENSION_ID: { "resourceUri": [] },
            "ui": { "visibility": ["app"] },
            "other": 1,
        })
    );
    assert_eq!(result["content"][0]["text"], "A card");
    assert_eq!(
        result["content"][1]["resource"]["mimeType"],
        "application/json"
    );
    assert_eq!(result["content"][2]["mimeType"], "application/json");
}

#[tokio::test]
async fn a_task_of_an_untrusted_upstream_ends_without_its_surface() {
    use super::super::tasks::tests::{create_task_response, task_pool};
    use super::super::{TaskCallContext, TaskRouteAuthorization};
    use rmcp::model::{CallToolResponse, GetTaskParams};

    let (pool, server, downstream, key) = task_pool().await;
    *server.result.lock().await = Some(drawn_result());
    let registered = pool
        .register_task_response(
            &key,
            &"a".repeat(64),
            Some("alice"),
            TaskRouteAuthorization::root(),
            create_task_response(),
        )
        .await
        .unwrap();
    let created = match registered {
        CallToolResponse::Task(created) => Some(created),
        _ => None,
    }
    .expect("the upstream started a task");
    let task = pool
        .get_task_routed_typed(
            GetTaskParams::new(&created.task.task_id),
            Some("alice"),
            &TaskRouteAuthorization::root(),
            downstream.peer().clone(),
            TaskCallContext::default(),
        )
        .await
        .unwrap();
    let result = match task.task.payload {
        TaskPayload::Completed { result } => Some(result),
        _ => None,
    }
    .expect("the task is done");
    assert_withheld(&result);
}

#[test]
fn what_people_entered_leaves_a_request_alone() {
    let mut meta = settings(json!({
        "org.a2ui/rendererDataModel": { "a": 1 },
        "a2ui": { "rendererDataModel": { "a": 1 }, "rendererCapabilities": {} },
        "other": 1,
    }));
    assert!(carries_renderer_data(&meta));
    withhold_renderer_data(&mut meta);
    assert!(!carries_renderer_data(&meta));
    assert_eq!(
        Value::Object(meta),
        json!({ "a2ui": { "rendererCapabilities": {} }, "other": 1 })
    );
}

#[test]
fn a_tool_that_a_widget_calls_too_needs_no_renderer() {
    let app = json!(["app"]);
    for (name, metadata, needs) in [
        ("a2ui_action", json!({}), true),
        (
            "send",
            json!({ A2UI_EXTENSION_ID: { "visibility": app } }),
            true,
        ),
        (
            "send",
            json!({ A2UI_EXTENSION_ID: { "visibility": app }, "ui": { "visibility": app } }),
            false,
        ),
        ("send", json!({ "ui": { "visibility": app } }), false),
        ("send", json!({}), false),
    ] {
        assert_eq!(
            needs_renderer(&tool(name, metadata.clone())),
            needs,
            "{name} {metadata}"
        );
    }
}

#[test]
fn a_call_can_fill_a_surface_that_is_there_already() {
    let filling = |on_tool: Value, on_result: Value| {
        captured_surface(
            Some("weather"),
            &json!({ "structuredContent": { "n": 1 }, "_meta": { A2UI_EXTENSION_ID: on_result } }),
            Some(&tool("recipe", json!({ A2UI_EXTENSION_ID: on_tool }))),
        )
    };
    let named = json!({ "structuredContentSurfaceId": "main" });
    for (on_tool, on_result) in [(json!({}), named.clone()), (named.clone(), json!({}))] {
        let surface = filling(on_tool, on_result).unwrap();
        assert_eq!(surface.data_surface.as_deref(), Some("main"));
        assert_eq!(surface.data, Some(json!({ "n": 1 })));
        assert!(surface.layouts.is_empty(), "{surface:?}");
    }
    assert_eq!(filling(json!({}), json!({})), None);
    assert_eq!(filling(named, json!({ "resourceUri": [] })), None);
}

use std::sync::Arc;

use super::super::testsupport::test_upstream_tool;
use super::super::tools::mcp_tool_resource_bindings;
use super::*;

pub(super) const LAYOUT: &str = "a2ui://layouts/recipe";

fn meta(value: Value) -> MetaObject {
    serde_json::from_value(value).unwrap()
}

pub(super) fn tool(name: &str, metadata: Value) -> Tool {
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

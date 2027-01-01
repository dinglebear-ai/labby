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
use super::super::{MAX_UPSTREAM_TOOLS, UpstreamPool};
use super::tests::{LAYOUT, tool};
use super::*;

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

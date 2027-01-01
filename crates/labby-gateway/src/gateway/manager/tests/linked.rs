//! What a call to a linked Labby says about the run it comes from.

use labby_codemode::{CodeModeCaller, CodeModeHost as _, CodeModeSurface, ExecCtx, ToolScope};
use rmcp::model::{
    CallToolRequestParams, CallToolResponse, CallToolResult, ContentBlock, CustomRequest,
    CustomResult, ErrorData, ExtensionCapabilities, ListToolsResult, PaginatedRequestParams,
    ServerCapabilities, ServerConfig, Tool, ToolAnnotations,
};
use rmcp::service::RequestContext;
use rmcp::{RoleServer, ServerHandler};
use serde_json::{Value, json};

use super::*;
use crate::upstream::pool::linked_wire::LINKED_EXTENSION_KEY;

fn reads(name: &'static str) -> Tool {
    Tool::new(name, "Reads", Arc::new(serde_json::Map::new()))
        .with_annotations(ToolAnnotations::new().read_only(true))
}

/// A linked Labby with a tool and a snippet, which notes the marker of each call.
#[derive(Clone, Default)]
struct MarkedCalls(Arc<std::sync::Mutex<Vec<(String, Value)>>>);

impl ServerHandler for MarkedCalls {
    fn get_info(&self) -> ServerConfig {
        let mut capabilities = ServerCapabilities::builder().enable_tools().build();
        let mut extensions = ExtensionCapabilities::new();
        extensions.insert(LINKED_EXTENSION_KEY.to_owned(), serde_json::Map::new());
        capabilities.extensions = Some(extensions);
        ServerConfig::new(capabilities)
    }

    async fn list_tools(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, ErrorData> {
        Ok(ListToolsResult::with_all_items(vec![reads("codemode")]))
    }

    async fn on_custom_request(
        &self,
        _request: CustomRequest,
        _context: RequestContext<RoleServer>,
    ) -> Result<CustomResult, ErrorData> {
        Ok(CustomResult::new(json!({
            "instance": "far",
            "revision": "1",
            "entries": [
                { "kind": "tool", "namespace": "tracker", "tool": reads("find") },
                { "kind": "snippet", "name": "parts" },
            ],
        })))
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        let marker = context.meta.0.0.get(LINKED_EXTENSION_KEY).cloned();
        self.0
            .lock()
            .expect("calls")
            .push((request.name.to_string(), marker.unwrap_or_default()));
        Ok(CallToolResult::success(vec![ContentBlock::text("{}")]).into())
    }
}

#[tokio::test]
async fn a_linked_labby_learns_how_far_a_run_came_and_whether_it_only_reads() {
    let _off = labels::Labels::off();
    let main = fixture_http_upstream("main");
    let (manager, pool) = code_mode_manager_with_pool(main.clone()).await;
    let labby = MarkedCalls::default();
    pool.install_tool_server_for_tests("main", labby.clone())
        .await;
    pool.reprobe_tools_for_upstream(&main)
        .await
        .expect("it answers");

    let caller = CodeModeCaller::TrustedLocal;
    let surface = CodeModeSurface::Mcp;
    let mut scope = ToolScope::default();
    let call = |scope: ToolScope| {
        let (manager, caller) = (&manager, &caller);
        async move {
            let ctx = ExecCtx::none();
            manager
                .call_tool("tracker::find", json!({}), caller, surface, &scope, ctx)
                .await
                .expect("the tool answers");
        }
    };
    call(scope.clone()).await;
    call(scope.clone().read_only()).await;
    // This run came over three links itself.
    scope.set_link_hops(3);
    call(scope.clone()).await;
    manager
        .call_linked_snippet(
            "main",
            "parts",
            json!({}),
            &caller,
            surface,
            &scope,
            &ExecCtx::none(),
            false,
        )
        .await
        .expect("the snippet answers");

    let find = "tracker::find".to_owned();
    assert_eq!(
        *labby.0.lock().expect("calls"),
        [
            (find.clone(), json!({ "hops": 1 })),
            (find.clone(), json!({ "hops": 1, "readOnly": true })),
            (find, json!({ "hops": 4 })),
            ("codemode".to_owned(), json!({ "hops": 4 })),
        ]
    );
}

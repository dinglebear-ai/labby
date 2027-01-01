//! Progress of a real Code Mode run, from a real upstream through the pool and
//! the real runner to the caller's wire.
use super::*;
use rmcp::model::{
    CallToolResponse, CallToolResult, ContentBlock, ListToolsResult, NumberOrString,
    ProgressNotificationParam, ProgressToken,
};
use rmcp::service::RequestContext;
use rmcp::{ErrorData, RoleServer};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt as _, BufReader};

/// The failed step must not be named with the first call.
const CODE: &str = r#"async () => {
    try { await codemode.step("Broken", async () => { throw new Error("no"); }); } catch {}
    await callTool("slow::work", {});
    return await codemode.step("Fetch PRs", async () => await callTool("slow::work", {}));
}"#;

/// Reports once, then takes long enough to be seen by a caller that looks
/// twice a second.
#[derive(Clone, Default)]
struct Slow(Arc<AtomicUsize>);

impl ServerHandler for Slow {
    fn get_info(&self) -> rmcp::model::ServerConfig {
        rmcp::model::ServerConfig::new(
            rmcp::model::ServerCapabilities::builder()
                .enable_tools()
                .build(),
        )
    }

    async fn list_tools(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, ErrorData> {
        // Read-only, so that identical runs share one execution.
        Ok(ListToolsResult::with_all_items(vec![
            Tool::new("work", "Work slowly", Arc::new(serde_json::Map::new())).with_annotations(
                rmcp::model::ToolAnnotations::new()
                    .read_only(true)
                    .destructive(false),
            ),
        ]))
    }

    async fn call_tool(
        &self,
        _request: CallToolRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        self.0.fetch_add(1, Ordering::SeqCst);
        let token = context.meta.get_progress_token().expect("a token");
        context
            .peer
            .notify_progress(
                ProgressNotificationParam::new(token, 1.0)
                    .with_total(3.0)
                    .with_message("half way"),
            )
            .await
            .expect("sent");
        tokio::time::sleep(Duration::from_millis(1_600)).await;
        Ok(CallToolResult::success(vec![ContentBlock::text("ok")]).into())
    }
}

/// Two identical read-only runs: one executes, the other joins it, and both
/// callers hear the same.
#[tokio::test]
async fn both_callers_of_a_shared_run_hear_its_steps_and_the_servers_progress() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let slow = Slow::default();
    let handler = slow.clone();
    let service = StreamableHttpService::new(
        move || Ok(handler.clone()),
        Arc::new(NeverSessionManager::default()),
        StreamableHttpServerConfig::default()
            .with_allowed_hosts(vec![address.to_string()])
            .with_json_response(true),
    );
    let upstream_task = tokio::spawn(async move {
        axum::serve(listener, axum::Router::new().nest_service("/mcp", service))
            .await
            .unwrap();
    });
    let mut upstream = fixture_upstream_config("slow");
    upstream.url = Some(format!("http://{address}/mcp"));
    upstream.proxy_resources = false;
    let pool = UpstreamPool::new();
    pool.discover_all(std::slice::from_ref(&upstream)).await;
    let manager =
        code_mode_manager_with_test_runner(true, vec![upstream], Some(Arc::new(pool))).await;

    let session = crate::mcp::server::next_relay_session_id();
    let callers = ["one", "two"].map(|name| {
        let mut server = test_server(
            completion_test_registry(),
            Some(Arc::clone(&manager)),
            crate::mcp::route_scope::McpRouteScope::Root,
        );
        server.transport_label = "stdio";
        server.relay_session_id = session;
        let (transport, client) = tokio::io::duplex(256 * 1024);
        let running = rmcp::service::serve_directly::<RoleServer, _, _, std::io::Error, _>(
            server, transport, None,
        );
        Box::pin(async move {
            let mut context = request_context_with_peer(running.peer().clone());
            context
                .meta
                .set_progress_token(ProgressToken(NumberOrString::String(name.into())));
            let arguments = serde_json::json!({ "code": CODE });
            let result = running
                .service()
                .call_tool_impl(
                    CallToolRequestParams::new(CODE_MODE_READ_TOOL_NAME)
                        .with_arguments(arguments.as_object().unwrap().clone()),
                    context,
                )
                .await
                .unwrap();
            assert_ne!(result.is_error, Some(true), "{result:?}");
            running.cancel().await.unwrap();
            let mut lines = BufReader::new(client).lines();
            let mut texts = Vec::new();
            while let Some(line) = lines.next_line().await.unwrap() {
                let message: Value = serde_json::from_str(&line).unwrap();
                assert_eq!(message["method"], "notifications/progress", "{line}");
                assert_eq!(message["params"]["progressToken"], name);
                texts.push(message["params"]["message"].as_str().unwrap().to_owned());
            }
            texts
        })
    });
    let heard = futures::future::join_all(callers).await;
    upstream_task.abort();
    assert_eq!(slow.0.load(Ordering::SeqCst), 2, "one run, two calls");
    for texts in heard {
        for want in [
            "slow::work 1/3 (half way)",
            "Fetch PRs · slow::work 1/3 (half way) · 1 call done",
        ] {
            assert!(texts.iter().any(|text| text == want), "{want}: {texts:?}");
        }
    }
}

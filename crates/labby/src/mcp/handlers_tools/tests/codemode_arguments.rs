//! Rejected `code` arguments through the public Code Mode entry points.
use super::{
    CODE_MODE_READ_TOOL_NAME, CODE_MODE_TOOL_NAME, CODE_MODE_UI_TOOL_NAME, code_mode_manager,
    completion_test_registry, scoped_context, test_server,
};
use rmcp::model::{CallToolRequestParams, CallToolResponse};
use rmcp::{RoleServer, ServerHandler};
use serde_json::{Value, json};

#[tokio::test]
async fn code_argument_errors_are_plain_sentences_on_every_code_mode_tool() {
    let server = test_server(
        completion_test_registry(),
        Some(code_mode_manager(true).await),
        crate::mcp::route_scope::McpRouteScope::Root,
    );
    let (transport, _client) = tokio::io::duplex(65_536);
    let running = rmcp::service::serve_directly::<RoleServer, _, _, std::io::Error, _>(
        server, transport, None,
    );
    let oversized = "a".repeat(crate::config::CodeModeConfig::default().max_source_bytes + 1);
    let too_long = format!(
        "code exceeds max length {} bytes",
        crate::config::CodeModeConfig::default().max_source_bytes
    );
    for tool in [
        CODE_MODE_TOOL_NAME,
        CODE_MODE_READ_TOOL_NAME,
        CODE_MODE_UI_TOOL_NAME,
    ] {
        for (args, message) in [
            (Some(json!({"code": 5})), "code must be a string"),
            (Some(json!({"code": [1]})), "code must be a string"),
            (Some(json!({"code": {"a": 1}})), "code must be a string"),
            (Some(json!({"code": null})), "code must be a string"),
            (None, "code must not be empty"),
            (Some(json!({})), "code must not be empty"),
            (Some(json!({"code": "  "})), "code must not be empty"),
            (Some(json!({"code": oversized.as_str()})), too_long.as_str()),
        ] {
            let mut request = CallToolRequestParams::new(tool);
            request.arguments = args.map(|args| args.as_object().unwrap().clone());
            let response = running
                .service()
                .call_tool(request, scoped_context(running.peer().clone(), &["lab"]))
                .await
                .unwrap();
            let CallToolResponse::Complete(result) = response else {
                panic!("{tool}: a rejected argument completes inline, got {response:?}")
            };
            assert_eq!(result.is_error, Some(true), "{tool}");
            let envelope = result.structured_content.as_ref().unwrap();
            assert_eq!(envelope["service"], tool);
            let error = &envelope["error"];
            assert_eq!(error["message"], message, "{tool}");
            assert_eq!(error["kind"], "invalid_param", "{tool}");
            assert_eq!(error["param"], "code", "{tool}");
            assert_eq!(error["recovery"]["action"], "revise_and_retry", "{tool}");
            assert_eq!(error["side_effects"], "none_expected", "{tool}");
            let text: Value =
                serde_json::from_str(&result.content[0].as_text().unwrap().text).unwrap();
            assert_eq!(&text, envelope, "{tool}");
        }
    }
    running.cancel().await.unwrap();
}

use super::*;

/// A script's `callTool("labby::...")` gets the router's own answer to
/// `params` that are not an object.
#[tokio::test]
async fn a_native_call_requires_object_params() {
    use labby_gateway::gateway::code_mode::native::CodeModeNativeProvider as _;
    let (transport, _client) = tokio::io::duplex(256 * 1024);
    let running = rmcp::service::serve_directly::<RoleServer, _, _, std::io::Error, _>(
        server(McpRouteScope::Root, &[]).await,
        transport,
        None,
    );
    let context = admin_context(running.peer().clone(), false);
    let guard = super::super::register_native_request(running.service(), &context);
    for (params, refused) in [
        (serde_json::json!("{\"action\":\"gateway.list\"}"), true),
        (serde_json::json!([]), true),
        (serde_json::json!({"action": "gateway.list"}), false),
    ] {
        let call = super::super::CallToolRequestParams::new("gateway").with_arguments(
            serde_json::Map::from_iter([
                ("action".to_owned(), serde_json::json!("schema")),
                ("params".to_owned(), params.clone()),
            ]),
        );
        let response = super::super::CanonicalNativeProvider
            .call(guard.token(), call, false, None, None)
            .await
            .expect("the router answers");
        let super::super::CallToolResponse::Complete(result) = response else {
            panic!("{params}: expected a completed result");
        };
        assert_eq!(result.is_error.unwrap_or(false), refused, "{result:?}");
        if refused {
            let text = &result.content[0].as_text().expect("text").text;
            let envelope: serde_json::Value = serde_json::from_str(text).unwrap();
            assert_eq!(envelope["error"]["kind"], "invalid_param");
            assert_eq!(envelope["error"]["message"], "params must be an object");
        }
    }
}

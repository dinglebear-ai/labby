use super::*;

/// `action` and `params` mean what an upstream's own schema says: the
/// whole dispatch forwards them in any type.
#[tokio::test]
async fn upstream_action_and_params_arguments_are_forwarded_in_any_type() {
    for (action, params) in [
        (json!("run"), json!("{\"limit\":1}")),
        (json!(5), json!([1, "two"])),
        (json!({"kind": "run"}), json!(false)),
        (json!(null), json!(null)),
    ] {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let pool = pool_with_upstream(
            in_process_modern_connection(SelfConfirmingServer {
                seen: Arc::clone(&seen),
            })
            .await,
            None,
        )
        .await;
        let server = proxy_test_server(pool).await;
        let manager = Arc::clone(server.gateway_manager.as_ref().unwrap());
        let mut config = manager.current_config().await;
        config.code_mode.enabled = false;
        manager.seed_config_unchecked_for_tests(config).await;
        let (transport, _client_half) = tokio::io::duplex(1024 * 1024);
        let running = rmcp::service::serve_directly::<RoleServer, _, _, std::io::Error, _>(
            server, transport, None,
        );
        let context =
            rmcp::service::RequestContext::new(NumberOrString::Number(1), running.peer().clone());
        let arguments = serde_json::Map::from_iter([
            ("action".to_string(), action),
            ("params".to_string(), params),
        ]);
        let mut request = CallToolRequestParams::new(TOOL_NAME).with_arguments(arguments.clone());
        request.meta = Some(elicitation_capable_meta());
        let response = running
            .service()
            .boxed_call_tool_response_impl(request, context)
            .await
            .expect("a response");
        let seen = seen_requests(&seen);
        assert_eq!(
            seen.len(),
            1,
            "{arguments:?} did not reach it: {response:?}"
        );
        assert_eq!(seen[0].arguments.as_ref(), Some(&arguments));
    }
}

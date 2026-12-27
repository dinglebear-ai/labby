use super::*;

#[tokio::test]
async fn a_daemon_lost_after_the_start_is_not_reported_as_nothing_sent() {
    drop(rustls::crypto::ring::default_provider().install_default());
    let server = MockServer::start().await;
    // Found once; later searches get no answer that identifies a daemon.
    Mock::given(method("GET"))
        .and(path("/health"))
        .respond_with(ResponseTemplate::new(200))
        .up_to_n_times(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/v1/gateway/actions"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([{"name": "gateway.reload"}])))
        .mount(&server)
        .await;
    for (action, answer) in [
        (
            "gateway.oauth.start",
            ResponseTemplate::new(200)
                .set_body_json(json!({"authorization_url": "https://example.test/authorize"})),
        ),
        (
            "gateway.oauth.wait",
            ResponseTemplate::new(503)
                .set_body_json(json!({"kind": "service_unavailable", "message": "stopping"})),
        ),
    ] {
        Mock::given(method("POST"))
            .and(path("/v1/gateway"))
            .and(header("x-labby-team-id", "team-one"))
            .and(body_partial_json(json!({"action": action})))
            .respond_with(answer)
            .expect(1)
            .mount(&server)
            .await;
    }
    let url = url::Url::parse(&server.uri()).unwrap();
    let mut config = LabConfig::default();
    config.mcp.host = url.host_str().map(str::to_owned);
    config.mcp.port = url.port();
    let manager = LazyGatewayManager::new(&config, false, Some("team-one"));
    let args = GatewayOauthUpstreamArgs {
        name: "one".to_owned(),
        open: false,
        wait: true,
        wait_timeout_secs: 1,
    };
    let format = OutputFormat::from_json_flag(
        true,
        crate::output::ColorPolicy::Plain,
        crate::output::RenderEnv::stdout(),
    );
    let error = run_gateway_oauth_start(&manager, &config, args, format)
        .await
        .expect_err("the wait fails");
    let error = error
        .downcast_ref::<crate::dispatch::error::ToolError>()
        .expect("a structured error")
        .to_agent_value();
    assert_eq!(error["side_effects"], "possible", "{error}");
    assert_eq!(error["message"], "stopping");
}

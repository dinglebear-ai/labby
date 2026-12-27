use super::*;

#[tokio::test]
async fn a_refused_connection_says_nothing_was_sent_and_how_to_start_labby() {
    ensure_tls_provider();
    // Free again once dropped, so nothing listens there.
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    drop(listener);
    for source in [ExplicitSource::Operator, ExplicitSource::Plugin] {
        let target = TargetSet::Explicit {
            base_url: normalize_base_url(&url).unwrap(),
            source,
        };
        let token = Some("probe-token-value".to_string());
        let error = match detect_targets(target, token, DISCOVERY_TIMEOUT, "test").await {
            Err(error) => error,
            Ok(_) => panic!("nothing listens there"),
        };
        let envelope = error.to_agent_value();
        assert_eq!(envelope["kind"], "service_unavailable");
        assert_eq!(envelope["side_effects"], "none_expected");
        assert_eq!(envelope["recovery"]["action"], "retry_later");
        let shown = crate::cli::diagnostics::render_failure(
            &json!({"command": "gateway status", "error": envelope}),
        );
        for expected in [
            url.as_str(),
            "refused",
            "No operation side effects are expected",
            "start it there with `labby serve`",
        ] {
            assert!(shown.contains(expected), "{expected} in {shown}");
        }
        assert!(!shown.contains("probe-token-value"), "{shown}");
    }
}

#[tokio::test]
async fn a_timeout_says_nothing_was_sent_only_before_the_action() {
    ensure_tls_provider();
    let server = MockServer::start().await;
    Mock::given(wiremock::matchers::any())
        .respond_with(ResponseTemplate::new(200).set_delay(Duration::from_secs(5)))
        .mount(&server)
        .await;
    let target = TargetSet::Explicit {
        base_url: normalize_base_url(&server.uri()).unwrap(),
        source: ExplicitSource::Operator,
    };
    let probe = match detect_targets(target, None, DISCOVERY_TIMEOUT, "test").await {
        Err(error) => error.to_agent_value(),
        Ok(_) => panic!("the probe gets no answer in time"),
    };
    assert_eq!(probe["side_effects"], "none_expected", "{probe}");
    assert!(probe["message"].as_str().unwrap().contains("timed out"));

    let sent = test_gateway(server.uri(), None)
        .with_dispatch_timeout(Duration::from_millis(300))
        .dispatch_action("gateway.list", json!({}))
        .await
        .expect_err("the action gets no answer in time")
        .to_agent_value();
    assert_eq!(sent["side_effects"], "possible", "{sent}");
    let requests = server.received_requests().await.unwrap();
    let posts = requests.iter().filter(|r| r.method.as_str() == "POST");
    assert_eq!(posts.count(), 1);
}

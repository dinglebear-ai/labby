use super::*;
#[test]
fn saved_custom_client_binding_is_preserved_but_default_document_can_migrate() {
    let server = Url::parse("https://lab.example").unwrap();
    for saved in [
        UpstreamOauthRegistration::Preregistered {
            client_id: "owned-client".into(),
            client_secret_env: None,
        },
        UpstreamOauthRegistration::ClientMetadataDocument {
            url: "https://client.example/custom.json".into(),
        },
    ] {
        assert!(
            preserve_client_selection(&server, None, Some(&saved))
                .unwrap()
                .is_some()
        );
        assert!(matches!(
            preserve_client_selection(
                &server,
                Some(UpstreamOauthRegistration::Dynamic),
                Some(&saved)
            )
            .unwrap(),
            Some(UpstreamOauthRegistration::Dynamic)
        ));
    }
    let default = UpstreamOauthRegistration::ClientMetadataDocument {
        url: server.join(CLIENT_METADATA_PATH).unwrap().into(),
    };
    assert!(
        preserve_client_selection(&server, None, Some(&default))
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn hosted_flow_completes_with_pkce_and_cleans_pending_on_failure_or_cancellation() {
    use wiremock::{
        Mock, MockServer, ResponseTemplate,
        matchers::{body_string_contains, method, path},
    };
    for outcome in ["success", "start-failure", "poll-failure", "cancel"] {
        let server = MockServer::start().await;
        let origin = Url::parse(&server.uri()).unwrap();
        let metadata: rmcp::transport::auth::AuthorizationMetadata = serde_json::from_value(serde_json::json!({
                "issuer": server.uri(), "authorization_endpoint":format!("{}/authorize", server.uri()),
                "token_endpoint":format!("{}/token", server.uri()), "code_challenge_methods_supported":["S256"],
                "native_callback_endpoint":format!("{}/native/callback", server.uri()),
                "native_poll_endpoint_v2":format!("{}/native/poll", server.uri()),
                "native_authorization_start_media_type":"application/vnd.labby.native-oauth-start+json",
                "authorization_response_iss_parameter_supported":true
            })).unwrap();
        Mock::given(path("/.well-known/oauth-authorization-server"))
            .respond_with(ResponseTemplate::new(200).set_body_json(&metadata))
            .mount(&server)
            .await;
        Mock::given(path("/authorize")).and(method("GET"))
                .respond_with(if outcome == "start-failure" { ResponseTemplate::new(400) } else {
                    ResponseTemplate::new(200).set_body_json(serde_json::json!({"authorization_url":"https://provider.example/authorize", "poll_token":"private-native-token"}))
                }).expect(1).mount(&server).await;
        Mock::given(path("/native/poll"))
            .and(method("POST"))
            .and(body_string_contains("private-native-token"))
            .respond_with(if outcome == "poll-failure" {
                ResponseTemplate::new(400)
            } else {
                ResponseTemplate::new(200).set_body_json(serde_json::json!({"code":"native-code"}))
            })
            .mount(&server)
            .await;
        Mock::given(path("/token")).and(method("POST"))
                .and(body_string_contains("code=native-code"))
                .and(body_string_contains("code_verifier="))
                .and(body_string_contains("native%2Fcallback"))
                .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({"access_token":"native-access", "token_type":"Bearer", "expires_in":3600})))
                .expect(u64::from(outcome == "success")).mount(&server).await;
        let temp = tempfile::tempdir().unwrap();
        let key = base64::engine::general_purpose::STANDARD.encode([7_u8; 32]);
        let mut config = upstream(
            &origin,
            &UpstreamOauthRegistration::Preregistered {
                client_id: "fixture-client".into(),
                client_secret_env: None,
            },
        )
        .unwrap();
        config.name = "operator-server-native-test".into();
        let native = NativeAuthorization::discover(origin.as_str(), &metadata)
            .unwrap()
            .unwrap();
        let runtime = build_upstream_oauth_runtime_with_redirect(
            std::slice::from_ref(&config),
            &auth_config(temp.path()),
            Some(&key),
            native.callback_uri().into(),
        )
        .await
        .unwrap()
        .unwrap();
        let theme = CliTheme::from_context(
            labby_output::OutputFormat::from_json_flag(
                false,
                labby_output::theme::ColorPolicy::Plain,
                labby_output::theme::RenderEnv::stderr(),
            )
            .render_context(),
        );
        if outcome == "cancel" {
            let (started, reached_browser) = tokio::sync::oneshot::channel();
            let mut flow = Box::pin(authorize_with_browser(
                &runtime,
                &config,
                native,
                theme,
                move |_| {
                    let _ = started.send(());
                    std::future::pending::<Result<()>>()
                },
            ));
            let early_result = tokio::select! {
                result = &mut flow => Some(result),
                result = tokio::time::timeout(Duration::from_secs(5), reached_browser) => {
                    result.expect("browser stage reached promptly").expect("browser stage signaled");
                    None
                }
            };
            drop(flow);
            assert!(
                early_result.is_none(),
                "{outcome}: flow ended before cancellation"
            );
        } else {
            let result =
                authorize_with_browser(&runtime, &config, native, theme, |url| async move {
                    assert_eq!(url, "https://provider.example/authorize");
                    Err(anyhow::anyhow!("fixture browser unavailable"))
                })
                .await;
            assert_eq!(
                result.is_ok(),
                outcome == "success",
                "{outcome}: hosted sign-in result did not match expected outcome"
            );
        }
        let requests = server.received_requests().await.unwrap();
        let start = requests
            .iter()
            .find(|req| req.url.path() == "/authorize")
            .expect("authorization started");
        let csrf = start
            .url
            .query_pairs()
            .find_map(|(key, value)| (key == "state").then(|| value.into_owned()))
            .unwrap();
        tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                if runtime
                    .sqlite
                    .find_upstream_oauth_state_owner(&csrf, 0)
                    .await
                    .unwrap()
                    .is_none()
                {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("pending state cleaned");
        if outcome != "success" {
            assert!(
                runtime
                    .sqlite
                    .find_upstream_oauth_credentials(&config.name, SUBJECT)
                    .await
                    .unwrap()
                    .is_none()
            );
        }
    }
}

#[test]
fn hosted_instructions_show_provider_url_without_loopback_or_secret_guidance() {
    use labby_output::theme::{ColorPolicy, RenderContext, RenderEnv};
    for (policy, tty, colored) in [
        (ColorPolicy::Color, false, true),
        (ColorPolicy::Plain, true, false),
        (ColorPolicy::Auto, false, false),
        (ColorPolicy::Auto, true, true),
    ] {
        let theme = CliTheme::from_context(RenderContext::from_policy(
            policy,
            RenderEnv {
                stream_is_tty: tty,
                no_color: false,
                term: Some("xterm-256color".into()),
                colorterm: Some("truecolor".into()),
                lang: Some("en_US.UTF-8".into()),
                lab_symbols: None,
                columns: Some(100),
                ci: false,
            },
        ));
        for opened in [true, false] {
            let mut output = Vec::new();
            present(
                "https://provider.example/authorize?state=public",
                opened,
                &mut output,
                theme,
            )
            .unwrap();
            let output = String::from_utf8(output).unwrap();
            assert!(output.contains("https://provider.example/authorize?state=public"));
            assert!(output.contains("continue automatically"));
            assert!(!output.contains("ssh -L"));
            assert!(!output.contains("127.0.0.1"));
            assert!(!output.contains("poll_token"));
            assert_eq!(output.contains("\x1b["), colored);
        }
    }
}

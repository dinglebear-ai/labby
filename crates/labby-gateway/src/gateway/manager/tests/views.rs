//! Projection / view tests: redaction, runtime views, protected-route index.

use crate::gateway::projection::{runtime_view, server_view_from_upstream};

use super::*;

#[tokio::test]
async fn clients_is_empty_without_a_wired_client_registry() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("config.toml");
    let manager = GatewayManager::new(path, GatewayRuntimeHandle::default());

    assert_eq!(
        manager.clients().await.expect("clients"),
        Vec::<crate::gateway::types::GatewayClientView>::new()
    );
}

#[tokio::test]
async fn clients_reflects_entries_pushed_to_the_wired_registry() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("config.toml");
    let client_registry = labby_runtime::client_registry::ClientRegistryHandle::default();
    let manager = GatewayManager::new(path, GatewayRuntimeHandle::default())
        .with_client_registry(client_registry.clone());

    client_registry
        .push(labby_runtime::client_registry::ConnectedClient {
            subject_tag: Some("sub:deadbeef".to_string()),
            authorized_client_id: Some("oauth-client-123".to_string()),
            client_name: Some("claude-code".to_string()),
            client_version: Some("1.2.3".to_string()),
            transport: "mcp".to_string(),
            connected_at: "2026-01-01T00:00:00Z".to_string(),
            last_seen_at: None,
            observation_count: 1,
            network_origin: Some("100.64.0.7".to_string()),
            user_agent: Some("claude-code/2.1".to_string()),
        })
        .await;

    let clients = manager.clients().await.expect("clients");
    assert_eq!(clients[0].network_origin.as_deref(), Some("100.64.0.7"));
    assert_eq!(clients[0].user_agent.as_deref(), Some("claude-code/2.1"));
    assert_eq!(clients.len(), 1);
    assert_eq!(
        clients[0].authorized_client_id.as_deref(),
        Some("oauth-client-123")
    );
    assert_eq!(clients[0].client_name.as_deref(), Some("claude-code"));
    // The redacted subject tag must survive the view projection unchanged —
    // this is the ONLY subject-shaped value that should ever reach this
    // dispatch-layer type; a raw subject must never appear here.
    assert_eq!(clients[0].subject.as_deref(), Some("sub:deadbeef"));
}

#[tokio::test]
async fn protected_route_add_updates_live_resolver_index() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("config.toml");
    let manager = GatewayManager::new(path, GatewayRuntimeHandle::default());

    manager
        .protected_route_add(fixture_protected_route("syslog"))
        .await
        .expect("add protected route");

    assert_eq!(
        manager
            .resolve_protected_route("mcp.example.com", "/syslog")
            .await
            .expect("route should be live")
            .name,
        "syslog"
    );
    assert_eq!(
        manager
            .resolve_protected_route_metadata(
                "mcp.example.com",
                "/.well-known/oauth-protected-resource/syslog",
            )
            .await
            .expect("metadata route should be live")
            .name,
        "syslog"
    );
}

#[tokio::test]
async fn manager_get_preserves_bearer_token_env_reference() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("config.toml");
    let manager = GatewayManager::new(path, GatewayRuntimeHandle::default());

    manager
        .replace_config_for_tests(vec![UpstreamConfig {
            secret_env: Default::default(),
            display_name: None,
            lifecycle: None,
            enabled: true,
            name: "fixture-http".to_string(),
            url: Some("http://127.0.0.1:9001".to_string()),
            transport: None,
            socket_path: None,
            headers: Default::default(),
            headers_env: Default::default(),
            agent_host_url: None,
            bearer_token_env: Some("FIXTURE_HTTP_TOKEN".to_string()),
            command: None,
            args: Vec::new(),
            env: BTreeMap::new(),
            proxy_resources: false,
            proxy_prompts: false,
            expose_tools: None,
            expose_resources: None,
            expose_prompts: None,
            proxy_skills: false,
            proxy_apps: false,
            expose_skills: None,
            code_mode_hint: None,
            oauth: None,
            imported_from: None,
            priority: 1.0,
        }])
        .await;

    let gateway = manager.get("fixture-http").await.expect("gateway");
    assert_eq!(
        gateway.config.bearer_token_env.as_deref(),
        Some("FIXTURE_HTTP_TOKEN")
    );
}

#[tokio::test]
async fn manager_get_redacts_sensitive_stdio_arguments() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("config.toml");
    let manager = GatewayManager::new(path, GatewayRuntimeHandle::default());

    manager
        .replace_config_for_tests(vec![UpstreamConfig {
            secret_env: Default::default(),
            display_name: None,
            lifecycle: None,
            enabled: true,
            name: "fixture-stdio".to_string(),
            url: None,
            transport: None,
            socket_path: None,
            headers: Default::default(),
            headers_env: Default::default(),
            agent_host_url: None,
            bearer_token_env: Some("FIXTURE_HTTP_TOKEN".to_string()),
            command: Some("env".to_string()),
            args: vec![
                "OPENAI_API_KEY=super-secret".to_string(),
                "npx".to_string(),
                "--access_token=abc123".to_string(),
                "--api-key=super-secret".to_string(),
            ],
            env: BTreeMap::new(),
            proxy_resources: false,
            proxy_prompts: false,
            expose_tools: None,
            expose_resources: None,
            expose_prompts: None,
            proxy_skills: false,
            proxy_apps: false,
            expose_skills: None,
            code_mode_hint: None,
            oauth: None,
            imported_from: None,
            priority: 1.0,
        }])
        .await;

    let gateway = manager.get("fixture-stdio").await.expect("gateway");
    assert_eq!(gateway.config.command.as_deref(), Some("env"));
    assert_eq!(
        gateway.config.args,
        vec![
            "OPENAI_API_KEY=[redacted]".to_string(),
            "npx".to_string(),
            "--access_token=[redacted]".to_string(),
            "--api-key=[redacted]".to_string(),
        ]
    );
}

#[tokio::test]
async fn server_view_redacts_sensitive_target_url_components() {
    let upstream = UpstreamConfig {
        secret_env: Default::default(),
        display_name: None,
        lifecycle: None,
        enabled: true,
        name: "fixture-http".to_string(),
        url: Some("http://user:pass@127.0.0.1:9001/callback?token=secret&mode=1".to_string()),
        transport: None,
        socket_path: None,
        headers: Default::default(),
        headers_env: Default::default(),
        agent_host_url: None,
        bearer_token_env: Some("FIXTURE_HTTP_TOKEN".to_string()),
        command: None,
        args: Vec::new(),
        env: BTreeMap::new(),
        proxy_resources: false,
        proxy_prompts: false,
        expose_tools: None,
        expose_resources: None,
        expose_prompts: None,
        proxy_skills: false,
        proxy_apps: false,
        expose_skills: None,
        code_mode_hint: None,
        oauth: None,
        imported_from: None,
        priority: 1.0,
    };

    let view = server_view_from_upstream(None, &upstream).await;

    assert_eq!(
        view.config_summary.target.as_deref(),
        Some("http://127.0.0.1:9001/callback?token=[redacted]&mode=1")
    );
}

#[tokio::test]
async fn server_view_redacts_invalid_target_urls() {
    let upstream = UpstreamConfig {
        secret_env: Default::default(),
        display_name: None,
        lifecycle: None,
        enabled: true,
        name: "fixture-http".to_string(),
        url: Some("http://user:pass@[::1".to_string()),
        transport: None,
        socket_path: None,
        headers: Default::default(),
        headers_env: Default::default(),
        agent_host_url: None,
        bearer_token_env: Some("FIXTURE_HTTP_TOKEN".to_string()),
        command: None,
        args: Vec::new(),
        env: BTreeMap::new(),
        proxy_resources: false,
        proxy_prompts: false,
        expose_tools: None,
        expose_resources: None,
        expose_prompts: None,
        proxy_skills: false,
        proxy_apps: false,
        expose_skills: None,
        code_mode_hint: None,
        oauth: None,
        imported_from: None,
        priority: 1.0,
    };

    let view = server_view_from_upstream(None, &upstream).await;

    assert_eq!(
        view.config_summary.target.as_deref(),
        Some("[invalid-url-redacted]")
    );
}

#[tokio::test]
async fn server_view_redacts_stdio_env_targets() {
    let upstream = UpstreamConfig {
        secret_env: Default::default(),
        display_name: None,
        lifecycle: None,
        enabled: true,
        name: "fixture-stdio".to_string(),
        url: None,
        transport: None,
        socket_path: None,
        headers: Default::default(),
        headers_env: Default::default(),
        agent_host_url: None,
        bearer_token_env: Some("FIXTURE_HTTP_TOKEN".to_string()),
        command: Some("env".to_string()),
        args: vec![
            "OPENAI_API_KEY=super-secret".to_string(),
            "npx".to_string(),
            "--access_token=abc123".to_string(),
        ],
        env: BTreeMap::new(),
        proxy_resources: false,
        proxy_prompts: false,
        expose_tools: None,
        expose_resources: None,
        expose_prompts: None,
        proxy_skills: false,
        proxy_apps: false,
        expose_skills: None,
        code_mode_hint: None,
        oauth: None,
        imported_from: None,
        priority: 1.0,
    };

    let view = server_view_from_upstream(None, &upstream).await;

    assert_eq!(view.config_summary.target.as_deref(), Some("env"));
}

#[tokio::test]
async fn runtime_view_includes_last_upstream_error() {
    let pool = UpstreamPool::new();
    let now = std::time::Instant::now();
    let mut entry = fixture_upstream_entry("broken-upstream", HashMap::new());
    entry.tool_health = UpstreamHealth::Unhealthy {
        consecutive_failures: 1,
    };
    entry.prompt_health = UpstreamHealth::Unhealthy {
        consecutive_failures: 1,
    };
    entry.resource_health = UpstreamHealth::Unhealthy {
        consecutive_failures: 1,
    };
    entry.tool_unhealthy_since = Some(now);
    entry.prompt_unhealthy_since = Some(now);
    entry.resource_unhealthy_since = Some(now);
    entry.tool_last_error = Some("stdio handshake failed".to_string());

    pool.insert_entry_for_tests("broken-upstream", entry).await;

    let runtime = runtime_view(Some(&pool), "broken-upstream", None).await;
    assert_eq!(
        runtime.last_error.as_deref(),
        Some("stdio handshake failed")
    );
    assert!(runtime.dependency_hint.is_none());
}

#[tokio::test]
async fn runtime_view_includes_dependency_hint_for_missing_leaf_dependency() {
    let pool = UpstreamPool::new();
    let now = std::time::Instant::now();
    let mut entry = fixture_upstream_entry("broken-upstream", HashMap::new());
    entry.tool_health = UpstreamHealth::Unhealthy {
        consecutive_failures: 1,
    };
    entry.tool_unhealthy_since = Some(now);
    entry.tool_last_error = Some("ffmpeg: command not found".to_string());

    pool.insert_entry_for_tests("broken-upstream", entry).await;

    let runtime = runtime_view(Some(&pool), "broken-upstream", None).await;
    let hint = runtime.dependency_hint.expect("dependency hint");
    assert_eq!(hint.package_hint.as_deref(), Some("ffmpeg"));
    assert_eq!(
        hint.install_command.as_deref(),
        Some("sudo apt install ffmpeg")
    );
}

#[tokio::test]
async fn runtime_view_preserves_non_benign_prompt_and_resource_errors() {
    let pool = UpstreamPool::new();
    let now = std::time::Instant::now();
    let mut entry = fixture_upstream_entry("partial-upstream", HashMap::new());
    entry.prompt_count = 3;
    entry.resource_count = 2;
    entry.prompt_health = UpstreamHealth::Unhealthy {
        consecutive_failures: 1,
    };
    entry.resource_health = UpstreamHealth::Unhealthy {
        consecutive_failures: 1,
    };
    entry.prompt_unhealthy_since = Some(now);
    entry.resource_unhealthy_since = Some(now);
    entry.prompt_last_error = Some("prompt listing unsupported".to_string());
    entry.resource_last_error = Some("resource listing unsupported".to_string());

    pool.insert_entry_for_tests("partial-upstream", entry).await;

    let runtime = runtime_view(Some(&pool), "partial-upstream", None).await;
    assert_eq!(
        runtime.last_error.as_deref(),
        Some("resource listing unsupported")
    );

    let mut upstream = fixture_http_upstream("partial-upstream");
    upstream.proxy_resources = true;
    let server = server_view_from_upstream(Some(&pool), &upstream).await;

    assert_eq!(server.warnings.len(), 1);
    assert_eq!(server.warnings[0].message, "resource listing unsupported");
}

#[tokio::test]
async fn runtime_view_ignores_method_not_found_capability_errors() {
    let pool = UpstreamPool::new();
    let now = std::time::Instant::now();
    let mut entry = fixture_upstream_entry("partial-upstream", HashMap::new());
    entry.prompt_count = 1;
    entry.resource_count = 1;
    entry.prompt_health = UpstreamHealth::Unhealthy {
        consecutive_failures: 1,
    };
    entry.resource_health = UpstreamHealth::Unhealthy {
        consecutive_failures: 1,
    };
    entry.prompt_unhealthy_since = Some(now);
    entry.resource_unhealthy_since = Some(now);
    entry.prompt_last_error = Some(
        "failed to list prompts from upstream: Mcp error: -32601: Method not found".to_string(),
    );
    entry.resource_last_error = Some(
        "failed to list resources from upstream: Mcp error: -32601: Method not found".to_string(),
    );

    pool.insert_entry_for_tests("partial-upstream", entry).await;

    let runtime = runtime_view(Some(&pool), "partial-upstream", None).await;
    assert_eq!(runtime.last_error, None);

    let mut upstream = fixture_http_upstream("partial-upstream");
    upstream.proxy_resources = true;
    let server = server_view_from_upstream(Some(&pool), &upstream).await;

    assert!(server.warnings.is_empty());
}

/// A prompt listing that *failed* must be visible, unlike one that is merely
/// absent. Both are kept out of `last_error` (so neither marks the upstream
/// disconnected), which used to mean both were discarded outright — leaving a
/// timed-out `prompts/list` indistinguishable from a server that has no
/// prompts. That is the confusion that hid bead lab-zfyxk.
#[tokio::test]
async fn genuine_prompt_discovery_failures_warn_without_marking_the_server_down() {
    let pool = crate::upstream::pool::testsupport::static_catalog_pool("partial-upstream").await;
    let mut entry = fixture_upstream_entry("partial-upstream", HashMap::new());
    entry.prompt_health = UpstreamHealth::Unhealthy {
        consecutive_failures: 1,
    };
    entry.prompt_last_error =
        Some("failed to list prompts from upstream: request timed out after 10s".to_string());
    pool.insert_entry_for_tests("partial-upstream", entry).await;

    let mut upstream = fixture_http_upstream("partial-upstream");
    upstream.proxy_prompts = true;
    let server = server_view_from_upstream(Some(&pool), &upstream).await;

    let warning = server
        .warnings
        .iter()
        .find(|warning| warning.code == "prompts_unavailable")
        .expect("a failed prompt listing must reach the operator as a warning");
    assert!(
        warning.message.contains("request timed out after 10s"),
        "the warning must carry the underlying cause, got: {}",
        warning.message
    );
    assert!(
        server.connected,
        "an optional capability failing must not take the whole upstream down; \
         its tools are unaffected"
    );
}

/// The counterpart: an upstream that simply does not implement prompts is
/// healthy, and must not be nagged about.
#[tokio::test]
async fn absent_prompt_capability_produces_no_warning() {
    let pool = UpstreamPool::new();
    let mut entry = fixture_upstream_entry("partial-upstream", HashMap::new());
    entry.prompt_last_error = Some(
        "failed to list prompts from upstream: Mcp error: -32601: Method not found".to_string(),
    );
    pool.insert_entry_for_tests("partial-upstream", entry).await;

    let mut upstream = fixture_http_upstream("partial-upstream");
    upstream.proxy_prompts = true;
    let server = server_view_from_upstream(Some(&pool), &upstream).await;

    assert!(
        !server
            .warnings
            .iter()
            .any(|warning| warning.code == "prompts_unavailable"),
        "a -32601 reply means the capability is absent, not broken; warnings: {:?}",
        server.warnings
    );
}

#[tokio::test]
async fn custom_gateway_connected_includes_resources_and_prompts() {
    let pool = crate::upstream::pool::testsupport::static_catalog_pool("partial-upstream").await;
    let mut upstream = fixture_http_upstream("partial-upstream");
    upstream.url = Some("http://127.0.0.1:9001/mcp".to_string());
    upstream.proxy_resources = true;
    let mut entry = fixture_upstream_entry("partial-upstream", HashMap::new());
    entry.prompt_count = 4;
    entry.resource_count = 2;

    pool.insert_entry_for_tests("partial-upstream", entry).await;

    let view = server_view_from_upstream(Some(&pool), &upstream).await;
    assert!(view.connected);
    assert!(view.warnings.is_empty());
    assert_eq!(view.exposed_resource_count, 2);
    assert_eq!(view.exposed_prompt_count, 4);
}

#[tokio::test]
async fn lazily_seeded_healthy_upstream_reports_connected_before_first_use() {
    // Regression: with lazy discovery the catalog is empty (0 tools) until an
    // upstream's first use. A seeded-but-healthy upstream must not render as
    // "Disconnected" just because no tools are exposed yet.
    let pool = UpstreamPool::new();
    let upstream = fixture_http_upstream("lazy-upstream");
    pool.seed_lazy_upstreams(std::slice::from_ref(&upstream))
        .await;

    let view = server_view_from_upstream(Some(&pool), &upstream).await;
    assert!(
        view.connected,
        "seeded healthy upstream should be connected"
    );
    assert!(view.surfaces.mcp.connected);
    assert_eq!(view.discovered_tool_count, 0);
    assert_eq!(view.warnings.len(), 1);
    assert_eq!(view.warnings[0].code, "catalog_warming");
    assert!(view.warnings[0].message.contains("catalog"));
}

#[tokio::test]
async fn an_upstream_whose_first_probe_failed_is_not_reported_as_connected() {
    // Bind and drop a listener so nothing answers on the port.
    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .and_then(|listener| listener.local_addr())
        .expect("free port")
        .port();
    let pool = UpstreamPool::new();
    let mut upstream = fixture_http_upstream("dead-upstream");
    upstream.url = Some(format!("http://127.0.0.1:{port}/mcp"));
    pool.seed_lazy_upstreams(std::slice::from_ref(&upstream))
        .await;

    pool.reprobe_tools_for_upstream_as(&upstream, None, None)
        .await
        .expect_err("nothing listens");

    let view = server_view_from_upstream(Some(&pool), &upstream).await;
    assert!(!view.connected && !view.surfaces.mcp.connected);
    assert_eq!(view.warnings.len(), 1, "{:?}", view.warnings);
    assert_ne!(view.warnings[0].code, "catalog_warming");
    assert!(
        pool.upstream_last_error("dead-upstream")
            .await
            .is_some_and(|error| error.starts_with("upstream connect failed:"))
    );
    assert_eq!(
        pool.upstream_tool_health("dead-upstream").await,
        Some(UpstreamHealth::Healthy),
        "a failed probe reports status and leaves the circuit breaker alone"
    );
}

#[tokio::test]
async fn oauth_upstream_with_empty_shared_catalog_is_not_reported_as_warming() {
    // Regression: OAuth upstreams (Asana, Linear, Notion) list tools per
    // authenticated subject, so the shared catalog never materializes. They
    // must not sit in "needs attention" behind a permanent warming warning.
    use labby_runtime::gateway_config::{
        UpstreamOauthConfig, UpstreamOauthMode, UpstreamOauthRegistration,
    };

    let pool = UpstreamPool::new();
    let mut upstream = fixture_http_upstream("oauth-upstream");
    upstream.oauth = Some(UpstreamOauthConfig {
        mode: UpstreamOauthMode::AuthorizationCodePkce,
        registration: UpstreamOauthRegistration::Preregistered {
            client_id: "test-client".to_string(),
            client_secret_env: None,
        },
        scopes: None,
        credential: Default::default(),
        additional_endpoint_origins: vec![],
        prefer_client_metadata_document: None,
    });
    pool.seed_lazy_upstreams(std::slice::from_ref(&upstream))
        .await;

    let view = server_view_from_upstream(Some(&pool), &upstream).await;
    assert!(view.connected);
    assert!(
        view.warnings.is_empty(),
        "OAuth upstreams have no shared catalog to warm; warnings: {:?}",
        view.warnings
    );
}

#[tokio::test]
async fn runtime_view_reports_zero_capability_healthy_upstream_connected() {
    let pool = crate::upstream::pool::testsupport::static_catalog_pool("empty-upstream").await;
    let upstream = fixture_http_upstream("empty-upstream");
    pool.seed_lazy_upstreams(std::slice::from_ref(&upstream))
        .await;
    pool.insert_entry_for_tests(
        "empty-upstream",
        fixture_upstream_entry("empty-upstream", HashMap::new()),
    )
    .await;

    let runtime = runtime_view(Some(&pool), "empty-upstream", None).await;
    let value = serde_json::to_value(runtime).expect("runtime serializes");

    assert_eq!(value["connected"], serde_json::json!(true));
    assert_eq!(value["tool_count"], serde_json::json!(0));
    assert_eq!(value["resource_count"], serde_json::json!(0));
    assert_eq!(value["prompt_count"], serde_json::json!(0));
}

#[tokio::test]
async fn errored_upstream_reports_disconnected_even_when_circuit_closed() {
    // An upstream with a recorded operator-visible error must surface as down
    // regardless of the optimistic seeded health default.
    let pool = UpstreamPool::new();
    let mut entry = fixture_upstream_entry("broken-upstream", HashMap::new());
    entry.tool_health = UpstreamHealth::Unhealthy {
        consecutive_failures: 1,
    };
    entry.tool_last_error = Some("auth required: 401 Unauthorized".to_string());
    pool.insert_entry_for_tests("broken-upstream", entry).await;

    let upstream = fixture_http_upstream("broken-upstream");
    let view = server_view_from_upstream(Some(&pool), &upstream).await;
    assert!(!view.connected, "errored upstream should be disconnected");
    assert!(!view.surfaces.mcp.connected);
    assert_eq!(
        view.warnings.first().map(|warning| warning.code.as_str()),
        Some("auth_failed")
    );
}

#[tokio::test]
async fn errored_upstream_reports_disconnected_even_with_stale_exposed_counts() {
    let pool = UpstreamPool::new();
    let mut entry = healthy_entry_with_tool("broken-upstream", "transcode");
    entry.tool_health = UpstreamHealth::Unhealthy {
        consecutive_failures: 1,
    };
    entry.tool_last_error = Some("ffmpeg: command not found".to_string());
    pool.insert_entry_for_tests("broken-upstream", entry).await;

    let upstream = fixture_http_upstream("broken-upstream");
    let view = server_view_from_upstream(Some(&pool), &upstream).await;
    assert!(
        !view.connected,
        "stale exposed counts must not hide current upstream errors"
    );
    assert!(!view.surfaces.mcp.connected);
    assert_eq!(view.exposed_tool_count, 1);
    assert_eq!(
        view.warnings.first().map(|warning| warning.code.as_str()),
        Some("missing_leaf_dependency")
    );
}

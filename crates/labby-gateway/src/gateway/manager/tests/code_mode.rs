#![allow(clippy::disallowed_methods)] // test fixtures construct upstream Tool values directly
//! Code Mode runtime readiness + tool resolution tests.
#![allow(clippy::panic)]

use labby_codemode::{CodeModeCaller, CodeModeHost, CodeModeSurface, ToolScope};
use labby_runtime::error::ToolError;
use serde_json::json;
use tracing_subscriber::layer::SubscriberExt;

use super::*;
use crate::gateway::code_mode::catalog_cache;

#[tokio::test]
async fn code_mode_host_prompt_rechecks_visibility_before_connecting() {
    for (priority, proxy, prompt, args, kind) in [
        (1.0, true, "malformed", json!({}), "invalid_param"),
        (0.0, true, "alpha/fixture", json!({}), "not_found"),
        (1.0, false, "alpha/fixture", json!({}), "forbidden"),
        (1.0, true, "alpha/fixture", json!(false), "invalid_param"),
        (1.0, true, "prompt::alpha::fixture", json!({}), "forbidden"),
    ] {
        let mut config = fixture_oauth_upstream("alpha", "http://unused.invalid/mcp");
        config.priority = priority;
        config.proxy_prompts = proxy;
        let (manager, pool) = code_mode_manager_with_pool(config).await;
        let error = CodeModeHost::get_prompt(
            &manager,
            prompt.into(),
            args,
            &CodeModeCaller::Scoped {
                host_context: Default::default(),
                capabilities: Default::default(),
                sub: None,
            },
            CodeModeSurface::Mcp,
            &ToolScope::default(),
            &|_| {},
        )
        .await
        .expect_err("request must be refused");
        assert_eq!(
            error.kind(),
            kind,
            "{prompt}, priority={priority}, proxy={proxy}"
        );
        assert_eq!(pool.connection_count_for_tests().await, 0);
    }
}

#[tokio::test]
async fn code_mode_resource_discovery_returns_readable_exposed_uris() {
    let server = wiremock::MockServer::start().await;
    let fallback = OneShotHttpResponder::new("status", Duration::ZERO);
    wiremock::Mock::given(wiremock::matchers::method("POST"))
        .respond_with(move |request: &wiremock::Request| {
            use wiremock::Respond;
            let body: serde_json::Value = serde_json::from_slice(&request.body).unwrap();
            let result = match body["method"].as_str().unwrap() {
                "server/discover" => json!({
                    "resultType": "complete", "supportedVersions": ["2026-07-28"],
                    "capabilities": {"tools": {}, "resources": {}},
                    "serverInfo": {"name": "resource-fixture", "version": "1"},
                    "ttlMs": 0, "cacheScope": "private"
                }),
                "resources/list" => json!({"resources": [
                    {"uri": "fixture://skill?revision=1", "name": "skill"},
                    {"uri": "fixture://hidden", "name": "hidden"}
                ]}),
                "resources/templates/list" => json!({"resourceTemplates": []}),
                "resources/read" => {
                    assert_eq!(body["params"]["uri"], "fixture://skill?revision=1");
                    json!({"contents": [{"uri": "fixture://skill?revision=1", "text": "fixture contract"}]})
                }
                _ => return fallback.respond(request),
            };
            wiremock::ResponseTemplate::new(200).set_body_json(json!({
                "jsonrpc": "2.0", "id": body["id"], "result": result
            }))
        })
        .mount(&server)
        .await;
    let mut config = fixture_http_upstream("alpha");
    config.url = Some(format!("{}/mcp", server.uri()));
    config.proxy_resources = true;
    config.expose_resources = Some(vec!["fixture://skill*".to_string()]);
    let (manager, pool) = code_mode_manager_with_pool(config).await;
    assert_eq!(pool.connection_count_for_tests().await, 0);
    let scope = ToolScope::scoped_namespaces(vec!["alpha".to_string()], Vec::new()).read_only();
    let blocked = scope.clone().with_resources_visible(false);
    assert_eq!(
        CodeModeHost::list_resources(
            &manager,
            "alpha".into(),
            &CodeModeCaller::TrustedLocal,
            CodeModeSurface::Mcp,
            &blocked
        )
        .await
        .unwrap_err()
        .kind(),
        "forbidden"
    );
    assert_eq!(
        CodeModeHost::read_resource(
            &manager,
            "lab://upstream/alpha/fixture://skill?revision=1".into(),
            &CodeModeCaller::TrustedLocal,
            CodeModeSurface::Mcp,
            &blocked,
            &|_| {}
        )
        .await
        .unwrap_err()
        .kind(),
        "forbidden"
    );
    assert_eq!(pool.connection_count_for_tests().await, 0);
    let discovered = CodeModeHost::list_resources(
        &manager,
        "alpha".to_string(),
        &CodeModeCaller::TrustedLocal,
        CodeModeSurface::Mcp,
        &scope,
    )
    .await
    .expect("cold resource discovery");
    let resources = discovered["resources"].as_array().unwrap();
    assert_eq!(resources.len(), 1, "hidden resource must not be advertised");
    let uri = resources[0]["uri"].as_str().unwrap();
    assert_eq!(uri, "lab://upstream/alpha/fixture://skill?revision=1");
    let read = CodeModeHost::read_resource(
        &manager,
        uri.to_string(),
        &CodeModeCaller::TrustedLocal,
        CodeModeSurface::Mcp,
        &scope,
        &|_| {},
    )
    .await
    .expect("use discovered URI unchanged");
    assert_eq!(read["contents"][0]["text"], "fixture contract");
    let listings = || async {
        server
            .received_requests()
            .await
            .unwrap()
            .iter()
            .filter(|request| {
                serde_json::from_slice::<serde_json::Value>(&request.body)
                    .is_ok_and(|body| body["method"] == "resources/list")
            })
            .count()
    };
    let first = listings().await;
    assert!(first > 0);
    assert_eq!(
        CodeModeHost::list_resources(
            &manager,
            "alpha".into(),
            &CodeModeCaller::TrustedLocal,
            CodeModeSurface::Mcp,
            &scope
        )
        .await
        .unwrap(),
        discovered
    );
    assert_eq!(listings().await, first);
    pool.set_resource_last_error_for_tests("alpha", Some("fixture unavailable".into()))
        .await;
    assert_eq!(
        CodeModeHost::list_resources(
            &manager,
            "alpha".into(),
            &CodeModeCaller::TrustedLocal,
            CodeModeSurface::Mcp,
            &scope
        )
        .await
        .unwrap_err()
        .kind(),
        "provider_unavailable"
    );
}

#[tokio::test]
async fn code_mode_resource_discovery_rejects_scope_and_disabled_proxy_before_connecting() {
    let config = fixture_http_upstream("alpha");
    let (manager, pool) = code_mode_manager_with_pool(config).await;
    for (scope, expected) in [
        (
            ToolScope::scoped_namespaces(vec!["beta".to_string()], Vec::new()),
            "forbidden",
        ),
        (ToolScope::default(), "not_found"),
    ] {
        let error = CodeModeHost::list_resources(
            &manager,
            "alpha".to_string(),
            &CodeModeCaller::TrustedLocal,
            CodeModeSurface::Mcp,
            &scope,
        )
        .await
        .expect_err("must reject before connecting");
        assert_eq!(error.kind(), expected);
    }
    assert_eq!(pool.connection_count_for_tests().await, 0);
}

#[tokio::test]
async fn code_mode_resource_discovery_uses_callers_oauth_connection() {
    #[derive(Clone)]
    struct Resources(&'static str);
    impl rmcp::ServerHandler for Resources {
        fn get_info(&self) -> rmcp::model::ServerConfig {
            rmcp::model::ServerConfig::new(
                rmcp::model::ServerCapabilities::builder()
                    .enable_resources()
                    .build(),
            )
        }

        async fn list_resources(
            &self,
            _request: Option<rmcp::model::PaginatedRequestParams>,
            _context: rmcp::service::RequestContext<rmcp::RoleServer>,
        ) -> Result<rmcp::model::ListResourcesResult, rmcp::ErrorData> {
            Ok(rmcp::model::ListResourcesResult::with_all_items(vec![
                rmcp::model::Resource::new(format!("fixture://{}", self.0), self.0),
            ]))
        }
    }
    let mut config = fixture_oauth_upstream("alpha", "http://unused.invalid/mcp");
    config.proxy_resources = true;
    let (manager, pool) = code_mode_manager_with_pool(config.clone()).await;
    for subject in ["alice", "bob"] {
        pool.install_test_subject_server_for_upstream(&config, subject, Resources(subject))
            .await;
    }
    for subject in ["alice", "bob"] {
        let caller = CodeModeCaller::Scoped {
            host_context: Default::default(),
            capabilities: labby_codemode::CodeModeCallerCapabilities {
                can_read: true,
                can_execute: false,
                can_use_snippets: false,
                is_admin: false,
            },
            sub: Some(subject.to_string()),
        };
        let listed = CodeModeHost::list_resources(
            &manager,
            "alpha".to_string(),
            &caller,
            CodeModeSurface::Mcp,
            &ToolScope::default(),
        )
        .await
        .expect("use the caller's cached OAuth connection");
        assert_eq!(listed["resources"].as_array().unwrap().len(), 1);
        assert_eq!(
            listed["resources"][0]["uri"],
            format!("lab://upstream/alpha/fixture://{subject}")
        );
    }
    assert_eq!(
        pool.connection_count_for_tests().await,
        0,
        "no global connection"
    );
}

#[tokio::test]
async fn code_mode_resource_discovery_rejects_empty_oauth_subject() {
    let mut config = fixture_oauth_upstream("alpha", "http://unused.invalid/mcp");
    config.proxy_resources = true;
    let (manager, pool) = code_mode_manager_with_pool(config).await;
    let error = CodeModeHost::list_resources(
        &manager,
        "alpha".to_string(),
        &CodeModeCaller::Scoped {
            host_context: Default::default(),
            capabilities: labby_codemode::CodeModeCallerCapabilities {
                can_read: true,
                can_execute: false,
                can_use_snippets: false,
                is_admin: false,
            },
            sub: Some(String::new()),
        },
        CodeModeSurface::Mcp,
        &ToolScope::default(),
    )
    .await
    .expect_err("OAuth discovery needs a subject");
    assert_eq!(error.kind(), "forbidden");
    assert_eq!(pool.connection_count_for_tests().await, 0);
}

#[tokio::test]
async fn code_mode_oauth_resource_read_rejects_empty_subject_before_connecting() {
    let mut config = fixture_oauth_upstream("alpha", "http://unused.invalid/mcp");
    config.proxy_resources = true;
    let (manager, pool) = code_mode_manager_with_pool(config).await;

    let error = CodeModeHost::read_resource(
        &manager,
        "lab://upstream/alpha/fixture://skill".to_string(),
        &CodeModeCaller::Scoped {
            host_context: Default::default(),
            capabilities: labby_codemode::CodeModeCallerCapabilities {
                can_read: true,
                can_execute: false,
                can_use_snippets: false,
                is_admin: false,
            },
            sub: Some(String::new()),
        },
        CodeModeSurface::Mcp,
        &ToolScope::default(),
        &|_| {},
    )
    .await
    .expect_err("OAuth resource reads need a non-empty caller subject");

    assert_eq!(error.kind(), "forbidden");
    assert!(
        error
            .to_string()
            .contains("requires a caller OAuth subject"),
        "error should explain how to recover: {error:?}"
    );
    assert_eq!(
        pool.connection_count_for_tests().await,
        0,
        "missing subject must be rejected before any upstream connection attempt"
    );
}

#[tokio::test]
async fn code_mode_resource_read_rejects_tool_ids_before_connecting() {
    let (manager, pool) = code_mode_manager_with_pool(fixture_http_upstream("alpha")).await;
    let error = CodeModeHost::read_resource(
        &manager,
        "alpha::fixture://skill".to_string(),
        &CodeModeCaller::TrustedLocal,
        CodeModeSurface::Mcp,
        &ToolScope::default(),
        &|_| {},
    )
    .await
    .expect_err("tool identifiers are not resource URIs");
    assert_eq!(error.kind(), "invalid_param");
    assert!(error.to_string().contains("codemode.listResources"));
    assert_eq!(pool.connection_count_for_tests().await, 0);
}

#[tokio::test]
async fn code_mode_local_resources_enforce_scope_and_report_limits() {
    let (manager, pool) = code_mode_manager_with_pool(fixture_http_upstream("alpha")).await;
    let listing = CodeModeHost::list_resources(
        &manager,
        "labby".into(),
        &CodeModeCaller::TrustedLocal,
        CodeModeSurface::Mcp,
        &ToolScope::default(),
    )
    .await
    .expect("local resource listing");
    assert!(
        listing["resources"]
            .as_array()
            .expect("resources")
            .iter()
            .any(|r| r["uri"] == "lab://gateway/limits")
    );
    let read = CodeModeHost::read_resource(
        &manager,
        "lab://gateway/limits".into(),
        &CodeModeCaller::TrustedLocal,
        CodeModeSurface::Mcp,
        &ToolScope::default().read_only(),
        &|_| {},
    )
    .await
    .expect("local limits");
    let limits: serde_json::Value =
        serde_json::from_str(read["contents"][0]["text"].as_str().expect("text")).expect("json");
    assert_eq!(
        limits["max_response_bytes"],
        manager.code_mode_config().await.max_response_bytes
    );
    assert!(
        limits["storage"]["max_calls_per_run"]
            .as_u64()
            .expect("effective calls")
            > 0
    );
    let scope = ToolScope::scoped_namespaces(vec!["alpha".into()], vec![]);
    let denied = CodeModeHost::read_resource(
        &manager,
        "lab://gateway/servers".into(),
        &CodeModeCaller::TrustedLocal,
        CodeModeSurface::Mcp,
        &scope,
        &|_| {},
    )
    .await
    .expect_err("scoped operator reads denied");
    assert_eq!(denied.kind(), "forbidden");
    assert_eq!(pool.connection_count_for_tests().await, 0);
}

#[tokio::test]
async fn code_mode_host_resource_read_connects_a_cold_upstream() {
    let mut upstream = fixture_http_upstream("alpha");
    upstream.proxy_resources = true;
    let (manager, _) = code_mode_manager_with_pool(upstream).await;
    let error = CodeModeHost::read_resource(
        &manager,
        "lab://upstream/alpha/fixture://skill".to_string(),
        &CodeModeCaller::TrustedLocal,
        CodeModeSurface::Mcp,
        &ToolScope::default(),
        &|_| {},
    )
    .await
    .expect_err("unreachable fixture must fail connection, not report a missing resource");
    assert!(
        matches!(error, ToolError::Sdk { sdk_kind, .. } if sdk_kind == "upstream_connect_error")
    );
}

#[tokio::test]
async fn code_mode_host_resource_read_checks_scope_before_connecting() {
    let mut upstream = fixture_http_upstream("alpha");
    upstream.proxy_resources = true;
    let (manager, pool) = code_mode_manager_with_pool(upstream).await;
    let error = CodeModeHost::read_resource(
        &manager,
        "lab://upstream/alpha/fixture://skill".to_string(),
        &CodeModeCaller::TrustedLocal,
        CodeModeSurface::Mcp,
        &ToolScope::scoped_namespaces(vec!["beta".to_string()], Vec::new()),
        &|_| {},
    )
    .await
    .expect_err("out-of-scope resource must be refused");
    assert!(matches!(error, ToolError::Sdk { sdk_kind, .. } if sdk_kind == "forbidden"));
    assert_eq!(pool.connection_count_for_tests().await, 0);
}

#[tokio::test]
async fn search_tools_seeds_cold_lazy_runtime_before_searching() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("config.toml");
    let manager = GatewayManager::new(path, GatewayRuntimeHandle::default());
    manager
        .seed_config_unchecked_for_tests(GatewayConfig {
            code_mode: CodeModeConfig {
                enabled: true,
                ..CodeModeConfig::default()
            },
            upstream: vec![fixture_http_upstream("alpha")],
            ..GatewayConfig::default()
        })
        .await;

    manager
        .ensure_search_runtime_ready(true, None, None)
        .await
        .expect_err("failed live discovery returns an actionable error");

    let pool = manager
        .current_pool()
        .await
        .expect("manager keeps a shared lazy pool installed");
    assert!(pool.cached_upstream_summary("alpha").await.is_some());
}

#[tokio::test]
async fn unauthenticated_code_mode_readiness_never_discovers_oauth_catalog() {
    let (manager, pool) =
        code_mode_manager_with_pool(fixture_oauth_upstream("private", "http://127.0.0.1:9/mcp"))
            .await;

    let tools = manager
        .code_mode_catalog_tools(true, None, None)
        .await
        .expect("OAuth upstreams are skipped without a subject");

    assert!(tools.is_empty());
    assert!(pool.healthy_tools().await.is_empty());
    assert_eq!(pool.connection_count_for_tests().await, 0);
}

#[tokio::test]
async fn scoped_code_mode_catalog_fails_when_allowed_upstream_is_unhealthy() {
    let (manager, pool) = code_mode_manager_with_upstreams(vec![
        fixture_http_upstream("alpha"),
        fixture_http_upstream("beta"),
    ])
    .await;
    pool.insert_entry_for_tests("beta", healthy_entry_with_tool("beta", "ping"))
        .await;
    let allowed = std::collections::BTreeSet::from(["alpha".to_string()]);

    let err = manager
        .code_mode_catalog_tools_allowed(true, None, None, Some(&allowed))
        .await
        .expect_err("healthy disallowed upstreams must not mask scoped connect failures");

    match err {
        ToolError::Sdk { sdk_kind, message } => {
            assert_eq!(sdk_kind, "upstream_connect_error");
            assert!(message.contains("alpha"));
            assert!(!message.contains("beta"));
        }
        other => panic!("expected upstream_connect_error sdk error, got {other:?}"),
    }
}

#[tokio::test]
async fn cold_connect_catalog_refresh_persists_the_cache_inside_the_scratch_dir() {
    let (manager, pool) =
        code_mode_manager_with_upstreams(vec![fixture_http_upstream("alpha")]).await;
    let tools = Arc::new(tokio::sync::RwLock::new(vec!["ping".to_string()]));
    pool.insert_live_tool_server_for_tests("alpha", tools).await;

    let refreshed = manager
        .code_mode_catalog_tools(true, None, None)
        .await
        .expect("live fixture peer reprobes successfully");
    assert!(
        refreshed
            .iter()
            .any(|tool| tool.tool.name.as_ref() == "ping")
    );

    let cache_path = manager.code_mode_catalog_cache_path();
    assert_eq!(
        cache_path.parent(),
        manager.path.parent(),
        "test managers pin the catalog cache next to their scratch config"
    );
    assert!(
        !cache_path.starts_with(labby_runtime::lab_home()),
        "test managers must never write the developer's Labby home: {}",
        cache_path.display()
    );
    let persisted = std::fs::read_to_string(&cache_path).expect("refresh persisted the cache");
    assert!(
        persisted.contains("\"ping\""),
        "persisted cache carries the refreshed tool: {persisted}"
    );
}

#[tokio::test]
async fn resolve_code_mode_upstream_tool_hides_priority_zero_upstreams() {
    let mut upstream = fixture_http_upstream("suppressed");
    upstream.priority = 0.0;
    let (manager, pool) = code_mode_manager_with_pool(upstream).await;
    pool.insert_entry_for_tests(
        "suppressed",
        healthy_entry_with_tool("suppressed", "secret-tool"),
    )
    .await;

    let err = manager
        .resolve_code_mode_upstream_tool("suppressed", "secret-tool", None, None)
        .await
        .expect_err("priority=0 upstream tools must not be invokable by code mode id");

    match err {
        ToolError::Sdk { sdk_kind, .. } => assert_eq!(sdk_kind, "unknown_tool"),
        other => panic!("expected unknown_tool sdk error, got {other:?}"),
    }
}

#[tokio::test]
async fn resolve_code_mode_upstream_tool_resolves_requested_upstream() {
    // resolve_code_mode_upstream_tool requires the codemode surface, gated
    // solely by code_mode.enabled, to be active.
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("config.toml");
    let runtime = GatewayRuntimeHandle::default();
    let pool = Arc::new(UpstreamPool::new());
    runtime.swap(Some(Arc::clone(&pool))).await;
    let manager = GatewayManager::new(path, runtime);
    manager
        .seed_config_unchecked_for_tests(GatewayConfig {
            code_mode: CodeModeConfig {
                enabled: true,
                ..CodeModeConfig::default()
            },
            upstream: vec![fixture_http_upstream("alpha")],
            ..GatewayConfig::default()
        })
        .await;
    pool.insert_entry_for_tests("alpha", healthy_entry_with_tool("alpha", "ping"))
        .await;

    let tool = manager
        .resolve_code_mode_upstream_tool("alpha", "ping", None, None)
        .await
        .expect("code mode should resolve requested upstream");

    assert_eq!(tool.tool.name.as_ref(), "ping");
}

#[tokio::test]
async fn admin_tool_browser_search_and_describe_use_the_live_manager_catalog() {
    let (manager, pool) = code_mode_manager_with_pool(fixture_http_upstream("alpha")).await;
    pool.insert_entry_for_tests("alpha", healthy_entry_with_tool("alpha", "ping"))
        .await;

    let searched = manager
        .search_admin_tools(Some("admin".to_string()), "alpha ping", 50)
        .await
        .expect("search live manager catalog");
    assert_eq!(searched.results.len(), 1);
    assert_eq!(searched.results[0].id, "alpha::ping");

    let described = manager
        .describe_admin_tool(Some("admin".to_string()), "alpha::ping")
        .await
        .expect("describe live manager catalog");
    assert_eq!(described.id, "alpha::ping");
    assert!(described.typescript.is_some());
    assert_eq!(pool.connection_count_for_tests().await, 0);
}

// Regression: the Cloudflare-parity surface exposes search+execute under
// `code_mode.enabled` (RootSynthetic). `execute`'s callTool must resolve
// upstream tools when `code_mode.enabled` is the active flag — the single
// toggle that exposes the surface. A prior merge gated resolution on a
// separate flag, so execute could never call a tool when the surface was
// exposed via code_mode (the only way it is exposed). The test suite did
// not cover this path, so it passed while the live server rejected callTool.
#[tokio::test]
async fn resolve_upstream_tool_works_with_code_mode_enabled() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("config.toml");
    let runtime = GatewayRuntimeHandle::default();
    let pool = Arc::new(UpstreamPool::new());
    runtime.swap(Some(Arc::clone(&pool))).await;
    let manager = GatewayManager::new(path, runtime);
    manager
        .seed_config_unchecked_for_tests(GatewayConfig {
            code_mode: CodeModeConfig {
                enabled: true,
                ..CodeModeConfig::default()
            },
            upstream: vec![fixture_http_upstream("alpha")],
            ..GatewayConfig::default()
        })
        .await;
    pool.insert_entry_for_tests("alpha", healthy_entry_with_tool("alpha", "ping"))
        .await;

    let tool = manager
        .resolve_code_mode_upstream_tool("alpha", "ping", None, None)
        .await
        .expect("execute callTool must resolve when code_mode surface is enabled");

    assert_eq!(tool.tool.name.as_ref(), "ping");
}

#[tokio::test]
async fn resolve_raw_upstream_tool_resolves_cached_tool_without_code_mode() {
    let upstream = fixture_http_upstream("alpha");
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("config.toml");
    let runtime = GatewayRuntimeHandle::default();
    let pool = Arc::new(UpstreamPool::new());
    runtime.swap(Some(Arc::clone(&pool))).await;
    let manager = GatewayManager::new(path, runtime);
    manager
        .seed_config_unchecked_for_tests(GatewayConfig {
            code_mode: CodeModeConfig {
                enabled: false,
                ..CodeModeConfig::default()
            },
            upstream: vec![upstream],
            ..GatewayConfig::default()
        })
        .await;
    pool.insert_entry_for_tests("alpha", healthy_entry_with_tool("alpha", "ping"))
        .await;

    let (upstream, tool) = manager
        .resolve_raw_upstream_tool("ping", None, None)
        .await
        .expect("raw proxy resolution should not require code_mode");

    assert_eq!(upstream, "alpha");
    assert_eq!(tool.tool.name.as_ref(), "ping");
}

#[tokio::test]
async fn raw_tool_lookup_does_not_probe_ambiguous_cold_upstreams() {
    let (alpha_server, alpha) =
        cold_http_upstream("alpha", OneShotHttpResponder::new("ping", Duration::ZERO)).await;
    let (beta_server, beta) =
        cold_http_upstream("beta", OneShotHttpResponder::new("pong", Duration::ZERO)).await;
    let (manager, _) = code_mode_manager_with_upstreams(vec![alpha, beta]).await;

    let error = manager
        .resolve_raw_upstream_tool("unknown", None, None)
        .await
        .expect_err("an unknown bare name cannot select a cold owner");
    assert_eq!(error.kind(), "unknown_tool");
    assert!(alpha_server.received_requests().await.unwrap().is_empty());
    assert!(beta_server.received_requests().await.unwrap().is_empty());

    let allowed = std::collections::BTreeSet::from(["alpha".to_owned()]);
    let (owner, _) = manager
        .resolve_raw_upstream_tool_scoped("ping", Some(&allowed), None, None, |_| true)
        .await
        .expect("one eligible cold owner can serve the first call");
    assert_eq!(owner, "alpha");
    let requests = alpha_server.received_requests().await.unwrap().len();
    assert!(requests > 0);
    let error = manager
        .resolve_raw_upstream_tool_scoped("unknown", Some(&allowed), None, None, |_| true)
        .await
        .expect_err("a warm catalog miss needs no network probe");
    assert_eq!(error.kind(), "unknown_tool");
    assert_eq!(
        alpha_server.received_requests().await.unwrap().len(),
        requests
    );
    assert!(beta_server.received_requests().await.unwrap().is_empty());
}

#[tokio::test]
async fn resolve_raw_upstream_tool_honors_qualified_upstream_name() {
    let (manager, pool) = code_mode_manager_with_upstreams(vec![
        fixture_http_upstream("alpha"),
        fixture_http_upstream("beta"),
    ])
    .await;
    pool.insert_entry_for_tests("alpha", healthy_entry_with_tool("alpha", "ping"))
        .await;
    pool.insert_entry_for_tests("beta", healthy_entry_with_tool("beta", "ping"))
        .await;

    let (upstream, tool) = manager
        .resolve_raw_upstream_tool("beta::ping", None, None)
        .await
        .expect("qualified raw tool should resolve requested upstream");

    assert_eq!(upstream, "beta");
    assert_eq!(tool.tool.name.as_ref(), "ping");
}

#[tokio::test]
async fn resolve_raw_upstream_tool_scoped_hides_priority_zero_upstreams() {
    let mut upstream = fixture_http_upstream("suppressed");
    upstream.priority = 0.0;
    let (manager, pool) = code_mode_manager_with_upstreams(vec![upstream]).await;
    pool.insert_entry_for_tests("suppressed", healthy_entry_with_tool("suppressed", "ping"))
        .await;
    let allowed = std::collections::BTreeSet::from(["suppressed".to_string()]);

    let err = manager
        .resolve_raw_upstream_tool_scoped("suppressed::ping", Some(&allowed), None, None, |_| true)
        .await
        .expect_err("priority=0 upstream tools must not be invokable through scoped raw proxy");

    match err {
        ToolError::Sdk { sdk_kind, .. } => assert_eq!(sdk_kind, "unknown_tool"),
        other => panic!("expected unknown_tool sdk error, got {other:?}"),
    }
}

#[tokio::test]
async fn advertised_subject_scoped_oauth_tool_normalizes_metadata_and_executes() {
    let upstream = fixture_oauth_upstream("private", "http://unused.invalid/mcp");
    let (manager, pool) = code_mode_manager_with_pool(upstream.clone()).await;
    pool.install_test_subject_tools_for_upstream(
        &upstream,
        "alice",
        vec![rmcp::model::Tool::new(
            "private_ping".to_string(),
            "### Private ping \u{2066}documentation\u{2069}",
            Arc::new(serde_json::Map::from_iter([
                ("type".to_string(), json!("object")),
                ("required".to_string(), json!(["query"])),
                (
                    "properties".to_string(),
                    json!({
                        "query": {
                            "type": "string",
                            "description": "### Query \u{2066}documentation\u{2069}",
                            "enum": ["\u{2066}exact\u{2069}"]
                        }
                    }),
                ),
            ])),
        )],
    )
    .await;
    let caller = CodeModeCaller::Scoped {
        host_context: Default::default(),
        capabilities: labby_codemode::CodeModeCallerCapabilities {
            can_read: true,
            can_execute: true,
            can_use_snippets: false,
            is_admin: false,
        },
        sub: Some("alice".to_string()),
    };

    let advertised = CodeModeHost::list_tools(
        &manager,
        &caller,
        CodeModeSurface::Mcp,
        &ToolScope::default(),
        false,
        false,
    )
    .await
    .expect("subject catalog is advertised");
    assert!(
        advertised
            .entries
            .iter()
            .any(|entry| entry.id == "private::private_ping")
    );

    let resolved = manager
        .resolve_code_mode_upstream_tool("private", "private_ping", None, Some("alice"))
        .await
        .expect("advertised Code Mode tool resolves");
    assert_eq!(resolved.tool.name.as_ref(), "private_ping");
    let description = resolved.tool.description.as_deref().expect("description");
    assert!(!description.contains("###"));
    assert!(!description.contains('\u{2066}'));
    assert!(!description.contains('\u{2069}'));
    let query_schema = &resolved.tool.input_schema["properties"]["query"];
    let query_description = query_schema["description"].as_str().unwrap();
    assert!(!query_description.contains("###"));
    assert!(!query_description.contains('\u{2066}'));
    assert!(!query_description.contains('\u{2069}'));
    // Documentation is normalized, but schema values remain exact. Both the
    // discovery contract and the final peer check must use this representation.
    assert_eq!(query_schema["enum"], json!(["\u{2066}exact\u{2069}"]));
    for selector in ["private_ping", "private::private_ping"] {
        let (owner, resolved) = manager
            .resolve_raw_upstream_tool(selector, None, Some("alice"))
            .await
            .expect("advertised raw tool resolves");
        assert_eq!(owner, "private");
        assert_eq!(resolved.tool.name.as_ref(), "private_ping");
    }

    CodeModeHost::call_tool(
        &manager,
        "private::private_ping",
        json!({"query": "\u{2066}exact\u{2069}"}),
        &caller,
        CodeModeSurface::Mcp,
        &ToolScope::default(),
        labby_codemode::ExecCtx::none(),
    )
    .await
    .expect("advertised subject-scoped tool executes through its subject peer");
}

#[tokio::test]
async fn annotated_read_only_fixture_is_searchable_describable_and_callable() {
    let mut upstream = fixture_oauth_upstream("fixture", "http://unused.invalid/mcp");
    // This positive fixture exercises both tool annotations and an exposed
    // resource; advertising tools alone does not enable resource proxying.
    upstream.proxy_resources = true;
    let (manager, pool) = code_mode_manager_with_pool(upstream.clone()).await;
    let annotated = |name: &str, annotations: rmcp::model::ToolAnnotations| {
        let mut tool = rmcp::model::Tool::new(
            name.to_string(),
            format!("{name} fixture"),
            Arc::new(serde_json::Map::new()),
        );
        tool.annotations = Some(annotations);
        tool
    };
    pool.install_test_subject_tools_for_upstream(
        &upstream,
        "reader",
        vec![
            annotated(
                "provider_status",
                rmcp::model::ToolAnnotations::new()
                    .read_only(true)
                    .destructive(false),
            ),
            rmcp::model::Tool::new(
                "unannotated".to_string(),
                "unannotated fixture",
                Arc::new(serde_json::Map::new()),
            ),
            annotated(
                "contradictory",
                rmcp::model::ToolAnnotations::new()
                    .read_only(true)
                    .destructive(true),
            ),
        ],
    )
    .await;
    let caller = CodeModeCaller::Scoped {
        host_context: Default::default(),
        capabilities: labby_codemode::CodeModeCallerCapabilities {
            can_read: true,
            can_execute: false,
            can_use_snippets: false,
            is_admin: false,
        },
        sub: Some("reader".to_string()),
    };
    let scope = ToolScope::default().read_only();

    let render = CodeModeHost::list_tools(
        &manager,
        &caller,
        CodeModeSurface::Mcp,
        &scope,
        false,
        false,
    )
    .await
    .expect("read-only fixture catalog");
    assert_eq!(
        render
            .entries
            .iter()
            .map(|entry| entry.id.as_str())
            .collect::<Vec<_>>(),
        vec!["fixture::provider_status"]
    );

    let searched = labby_codemode::search_visible_tools(&render.entries, &scope, "provider", 10)
        .expect("search annotated fixture");
    assert_eq!(searched.results[0].id, "fixture::provider_status");
    let described =
        labby_codemode::describe_visible_tool(&render.entries, &scope, "fixture::provider_status")
            .expect("describe annotated fixture");
    assert_eq!(described.id, "fixture::provider_status");

    CodeModeHost::call_tool(
        &manager,
        "fixture::provider_status",
        json!({}),
        &caller,
        CodeModeSurface::Mcp,
        &scope,
        labby_codemode::ExecCtx::none(),
    )
    .await
    .expect("call annotated read-only fixture");
    let resource = CodeModeHost::read_resource(
        &manager,
        "lab://upstream/fixture/fixture://skill".to_string(),
        &caller,
        CodeModeSurface::Mcp,
        &scope,
        &|_| {},
    )
    .await
    .expect("read proxied fixture resource");
    assert_eq!(resource["contents"], json!([]));

    pool.install_test_subject_tools_for_upstream(
        &upstream,
        "reader",
        vec![
            annotated(
                "provider_status",
                rmcp::model::ToolAnnotations::new()
                    .read_only(true)
                    .destructive(false),
            ),
            annotated(
                "operation_status",
                rmcp::model::ToolAnnotations::new()
                    .read_only(true)
                    .destructive(false),
            ),
        ],
    )
    .await;
    let refreshed = CodeModeHost::list_tools(
        &manager,
        &caller,
        CodeModeSurface::Mcp,
        &scope,
        false,
        false,
    )
    .await
    .expect("refreshed read-only fixture catalog");
    assert_eq!(
        refreshed
            .entries
            .iter()
            .map(|entry| entry.id.as_str())
            .collect::<Vec<_>>(),
        vec!["fixture::operation_status", "fixture::provider_status"]
    );
}

#[tokio::test]
async fn code_mode_enabled_reads_code_mode_config() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("config.toml");
    let manager = GatewayManager::new(path, GatewayRuntimeHandle::default());

    manager
        .seed_config_unchecked_for_tests(GatewayConfig {
            code_mode: CodeModeConfig {
                enabled: true,
                ..CodeModeConfig::default()
            },
            ..GatewayConfig::default()
        })
        .await;

    // PRESENCE: code_mode_enabled() reflects code_mode.enabled = true
    assert!(
        manager.code_mode_enabled().await,
        "code_mode_enabled() must return true when code_mode.enabled = true"
    );
}

#[tokio::test]
async fn code_mode_host_list_tools_honors_scoped_namespaces() {
    let (manager, pool) = code_mode_manager_with_upstreams(vec![
        fixture_http_upstream("alpha"),
        fixture_http_upstream("beta"),
    ])
    .await;
    pool.insert_entry_for_tests("alpha", healthy_entry_with_tool("alpha", "ping"))
        .await;
    pool.insert_entry_for_tests("beta", healthy_entry_with_tool("beta", "pong"))
        .await;

    let render = CodeModeHost::list_tools(
        &manager,
        &CodeModeCaller::TrustedLocal,
        CodeModeSurface::Mcp,
        &ToolScope::scoped_namespaces(vec!["alpha".to_string()], Vec::new()),
        false,
        false,
    )
    .await
    .expect("scoped Code Mode host catalog");

    let ids = render
        .entries
        .iter()
        .map(|entry| entry.id.as_str())
        .collect::<Vec<_>>();
    assert_eq!(ids, vec!["alpha::ping"]);
}

#[tokio::test]
async fn code_mode_catalog_preserves_upstream_output_schema_for_describe_types() {
    let output_schema = json!({
        "type": "object",
        "properties": {
            "ok": { "type": "boolean" },
            "message": { "type": "string" }
        },
        "required": ["ok"],
        "additionalProperties": false
    });
    let (manager, pool) =
        code_mode_manager_with_upstreams(vec![fixture_http_upstream("alpha")]).await;
    pool.insert_entry_for_tests(
        "alpha",
        healthy_entry_with_typed_tool("alpha", "typed", output_schema.clone()),
    )
    .await;

    let render = CodeModeHost::list_tools(
        &manager,
        &CodeModeCaller::TrustedLocal,
        CodeModeSurface::Mcp,
        &ToolScope::default(),
        false,
        false,
    )
    .await
    .expect("Code Mode host catalog");
    let entry = render
        .entries
        .iter()
        .find(|entry| entry.id == "alpha::typed")
        .expect("typed tool entry");

    assert_eq!(entry.output_schema, Some(output_schema));
    assert!(
        entry.dts.contains("type AlphaTypedOutput = {"),
        "dts must define a concrete output type, got: {}",
        entry.dts
    );
    assert!(
        entry.dts.contains("ok: boolean;"),
        "dts must render output properties, got: {}",
        entry.dts
    );
    assert!(
        !entry.signature.contains("Promise<unknown>"),
        "signature must not degrade typed output to unknown: {}",
        entry.signature
    );

    let warmed = CodeModeHost::list_tools(
        &manager,
        &CodeModeCaller::TrustedLocal,
        CodeModeSurface::Mcp,
        &ToolScope::default(),
        false,
        false,
    )
    .await
    .expect("same catalog serves from render cache");
    assert_eq!(warmed.fingerprint, render.fingerprint);

    let changed_schema = json!({
        "type": "object",
        "properties": { "count": { "type": "integer" } },
        "required": ["count"]
    });
    pool.insert_entry_for_tests(
        "alpha",
        healthy_entry_with_typed_tool("alpha", "typed", changed_schema.clone()),
    )
    .await;
    let changed = CodeModeHost::list_tools(
        &manager,
        &CodeModeCaller::TrustedLocal,
        CodeModeSurface::Mcp,
        &ToolScope::default(),
        false,
        false,
    )
    .await
    .expect("changed schema invalidates render cache");
    assert_ne!(changed.fingerprint, render.fingerprint);
    assert_eq!(
        changed
            .entries
            .iter()
            .find(|entry| entry.id == "alpha::typed")
            .and_then(|entry| entry.output_schema.clone()),
        Some(changed_schema)
    );
}

#[tokio::test]
async fn code_mode_host_list_tools_for_mcp_cold_connects_with_a_finite_budget() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind hanging upstream fixture");
    let addr = listener.local_addr().expect("listener addr");
    tokio::spawn(async move {
        while let Ok((socket, _)) = listener.accept().await {
            tokio::spawn(async move {
                let _socket = socket;
                tokio::time::sleep(Duration::from_secs(5)).await;
            });
        }
    });

    let mut hanging = fixture_http_upstream("alpha");
    hanging.url = Some(format!("http://{addr}/mcp"));
    let beta_config = fixture_http_upstream("beta");
    let upstreams = vec![hanging, beta_config];
    let (manager, pool) = code_mode_manager_with_upstreams(upstreams.clone()).await;
    manager
        .seed_config_unchecked_for_tests(GatewayConfig {
            code_mode: CodeModeConfig {
                enabled: true,
                timeout_ms: 2_000,
                ..CodeModeConfig::default()
            },
            upstream: upstreams,
            ..GatewayConfig::default()
        })
        .await;
    let mut beta = healthy_entry_with_tool("beta", "ping");
    let ping = beta.tools.get_mut("ping").expect("fixture tool");
    ping.destructive = false;
    ping.tool.annotations = Some(rmcp::model::ToolAnnotations::new().read_only(true));
    pool.insert_entry_for_tests("beta", beta).await;

    let started = std::time::Instant::now();
    let render = tokio::time::timeout(
        Duration::from_secs(3),
        CodeModeHost::list_tools(
            &manager,
            &CodeModeCaller::Scoped {
                host_context: Default::default(),
                capabilities: labby_codemode::CodeModeCallerCapabilities {
                    can_read: true,
                    can_execute: false,
                    can_use_snippets: false,
                    is_admin: false,
                },
                sub: Some("user-1".to_string()),
            },
            CodeModeSurface::Mcp,
            &ToolScope::default().read_only(),
            false,
            false,
        ),
    )
    .await
    .expect("MCP proxy cold-connect budget must be finite")
    .expect("MCP Code Mode proxy generation should retain healthy tools");
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "MCP catalog refresh must leave sandbox time instead of waiting for the hanging upstream"
    );

    let ids = render
        .entries
        .iter()
        .map(|entry| entry.id.as_str())
        .collect::<Vec<_>>();
    assert_eq!(ids, vec!["beta::ping"]);
}

#[tokio::test]
async fn warm_code_mode_catalog_does_not_wait_for_an_unrelated_hanging_upstream() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind hanging upstream fixture");
    let addr = listener.local_addr().expect("listener addr");
    tokio::spawn(async move {
        while let Ok((socket, _)) = listener.accept().await {
            tokio::spawn(async move {
                let _socket = socket;
                tokio::time::sleep(Duration::from_secs(5)).await;
            });
        }
    });

    let mut hanging = fixture_http_upstream("alpha");
    hanging.url = Some(format!("http://{addr}/mcp"));
    let upstreams = vec![hanging, fixture_http_upstream("beta")];
    let (manager, pool) = code_mode_manager_with_upstreams(upstreams.clone()).await;
    manager
        .seed_config_unchecked_for_tests(GatewayConfig {
            gateway: labby_runtime::gateway_config::GatewayPreferences {
                auto_reconnect: true,
                ..Default::default()
            },
            code_mode: CodeModeConfig {
                enabled: true,
                timeout_ms: 4_000,
                ..CodeModeConfig::default()
            },
            upstream: upstreams,
            ..GatewayConfig::default()
        })
        .await;
    let mut beta = healthy_entry_with_tool("beta", "ping");
    let ping = beta.tools.get_mut("ping").expect("fixture tool");
    ping.destructive = false;
    ping.tool.annotations = Some(rmcp::model::ToolAnnotations::new().read_only(true));
    pool.insert_entry_for_tests("beta", beta).await;

    let render = tokio::time::timeout(
        Duration::from_secs(1),
        CodeModeHost::list_tools(
            &manager,
            &CodeModeCaller::TrustedLocal,
            CodeModeSurface::Mcp,
            &ToolScope::default().read_only(),
            false,
            false,
        ),
    )
    .await
    .expect("a warm catalog must not wait for an unrelated upstream")
    .expect("healthy cached tools remain available");
    assert_eq!(render.entries.len(), 1);
    assert_eq!(render.entries[0].id, "beta::ping");
}

#[tokio::test]
async fn warm_catalog_publishes_changed_tools_to_the_one_shot_cache() {
    let upstream = fixture_http_upstream("alpha");
    let (manager, pool) = code_mode_manager_with_upstreams(vec![upstream.clone()]).await;
    manager
        .seed_config_unchecked_for_tests(GatewayConfig {
            gateway: labby_runtime::gateway_config::GatewayPreferences {
                auto_reconnect: true,
                ..Default::default()
            },
            code_mode: CodeModeConfig {
                enabled: true,
                ..CodeModeConfig::default()
            },
            upstream: vec![upstream],
            ..GatewayConfig::default()
        })
        .await;
    let cache_path = manager.code_mode_catalog_cache_path();

    for name in ["ping", "pong"] {
        pool.insert_entry_for_tests("alpha", healthy_entry_with_tool("alpha", name))
            .await;
        manager
            .code_mode_catalog_tools(true, None, None)
            .await
            .expect("warm catalog is available without network refresh");
        tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                if std::fs::read_to_string(&cache_path)
                    .is_ok_and(|persisted| persisted.contains(&format!("\"{name}\"")))
                {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("background publication updates the one-shot cache");
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

#[tokio::test]
async fn warm_non_cold_catalog_skips_tasks_for_healthy_upstreams() {
    let upstreams = vec![
        fixture_http_upstream("alpha"),
        fixture_http_upstream("beta"),
    ];
    let (manager, pool) = code_mode_manager_with_upstreams(upstreams).await;
    pool.insert_entry_for_tests("alpha", healthy_entry_with_tool("alpha", "ping"))
        .await;
    pool.insert_entry_for_tests("beta", healthy_entry_with_tool("beta", "pong"))
        .await;

    for _ in 0..3 {
        let tools = manager
            .code_mode_catalog_tools(false, None, None)
            .await
            .expect("healthy catalog available");
        assert_eq!(tools.len(), 2);
    }
    assert_eq!(
        manager
            .code_mode_warm_up_task_spawns
            .load(Ordering::Relaxed),
        0,
        "healthy upstreams should be filtered before task creation"
    );
}

#[tokio::test(start_paused = true)]
async fn warm_public_catalog_bounds_cold_oauth_subject_enumeration() {
    let public = fixture_http_upstream("public");
    let private = fixture_oauth_upstream("private", "http://127.0.0.1:9/mcp");
    let upstreams = vec![public, private.clone()];
    let (manager, pool) = code_mode_manager_with_upstreams(upstreams.clone()).await;
    manager
        .seed_config_unchecked_for_tests(GatewayConfig {
            gateway: labby_runtime::gateway_config::GatewayPreferences {
                auto_reconnect: true,
                ..Default::default()
            },
            code_mode: CodeModeConfig {
                enabled: true,
                ..CodeModeConfig::default()
            },
            upstream: upstreams,
            ..GatewayConfig::default()
        })
        .await;
    pool.insert_entry_for_tests("public", healthy_entry_with_tool("public", "ping"))
        .await;
    pool.register_upstream_config_for_tests(&private);
    let lock = pool
        .subject_connect_lock_for_tests("private", "alice")
        .await;
    let guard = lock.lock().await;

    for _ in 0..2 {
        let catalog = manager.code_mode_catalog_tools(true, None, Some("alice"));
        tokio::pin!(catalog);
        assert!(futures::poll!(&mut catalog).is_pending());
        let tools = tokio::time::timeout(Duration::from_secs(2), catalog)
            .await
            .expect("OAuth enumeration has a finite virtual-time budget")
            .expect("warm public catalog remains available");
        assert_eq!(tool_ids(&tools), vec!["public::ping"]);
    }

    // Startup can republish an unchanged config before subject discovery begins.
    let allowed = names(&["public"]);
    let writer = pool.hold_catalog_writer_for_tests().await;
    let catalog =
        manager.code_mode_catalog_tools_allowed(true, None, Some("alice"), Some(&allowed));
    tokio::pin!(catalog);
    assert!(futures::poll!(&mut catalog).is_pending());
    {
        let _publication = manager.publication_barrier.write().await;
        let cfg = manager.config.read().await.clone();
        manager.publish_runtime_config(cfg).await;
    }
    drop(writer);
    assert_eq!(
        tool_ids(&catalog.await.expect("public catalog")),
        vec!["public::ping"]
    );

    for replace_pool in [false, true] {
        let catalog = manager.code_mode_catalog_tools(true, None, Some("alice"));
        tokio::pin!(catalog);
        assert!(futures::poll!(&mut catalog).is_pending());
        if replace_pool {
            manager.runtime.swap(None).await;
        } else {
            let cfg = manager.config.read().await.clone();
            manager.seed_config_unchecked_for_tests(cfg).await;
        }
        assert!(
            catalog
                .await
                .expect("discard superseded catalog")
                .is_empty()
        );
    }
    drop(guard);
}

#[tokio::test]
async fn full_warm_up_allowance_skips_later_public_catalog_read() {
    let private = fixture_oauth_upstream("private", "http://127.0.0.1:9/mcp");
    let (manager, pool) =
        code_mode_manager_with_upstreams(vec![private.clone(), fixture_http_upstream("public")])
            .await;
    manager
        .config
        .write()
        .await
        .gateway
        .upstream_discovery_concurrency = Some(1);
    pool.register_upstream_config_for_tests(&private);
    let _writer = pool.hold_catalog_writer_for_tests().await;
    tokio::time::timeout(
        Duration::from_millis(300),
        manager.ensure_search_runtime_ready(false, None, Some("alice")),
    )
    .await
    .expect("a full request must not await the next public cache check")
    .expect("warm-up scheduled");
    assert_eq!(
        manager
            .code_mode_warm_up_task_spawns
            .load(Ordering::Relaxed),
        1
    );
}

#[tokio::test]
async fn cold_oauth_subject_enumeration_does_not_hold_the_config_lock() {
    let public = fixture_http_upstream("public");
    let private = fixture_oauth_upstream("private", "http://127.0.0.1:9/mcp");
    let upstreams = vec![public, private.clone()];
    let (manager, pool) = code_mode_manager_with_upstreams(upstreams.clone()).await;
    manager
        .seed_config_unchecked_for_tests(GatewayConfig {
            gateway: labby_runtime::gateway_config::GatewayPreferences {
                auto_reconnect: true,
                ..Default::default()
            },
            code_mode: CodeModeConfig {
                enabled: true,
                ..CodeModeConfig::default()
            },
            upstream: upstreams,
            ..GatewayConfig::default()
        })
        .await;
    pool.insert_entry_for_tests("public", healthy_entry_with_tool("public", "ping"))
        .await;
    pool.register_upstream_config_for_tests(&private);
    let lock = pool
        .subject_connect_lock_for_tests("private", "alice")
        .await;
    let guard = lock.lock().await;

    let catalog = tokio::spawn({
        let manager = manager.clone();
        async move {
            manager
                .code_mode_catalog_tools(true, None, Some("alice"))
                .await
        }
    });
    // The held subject connection keeps the request in OAuth enumeration for
    // its one-second budget.
    tokio::time::sleep(Duration::from_millis(200)).await;

    // A writer queued behind a held read guard also stalls every later reader.
    tokio::time::timeout(Duration::from_millis(250), async {
        drop(manager.config.write().await);
        manager.code_mode_config().await
    })
    .await
    .expect("subject enumeration must not hold the gateway config lock");
    assert!(
        !catalog.is_finished(),
        "fixture must keep the request inside subject enumeration"
    );

    let tools = catalog
        .await
        .expect("catalog task completes")
        .expect("warm public catalog remains available");
    assert_eq!(tool_ids(&tools), vec!["public::ping"]);
    drop(guard);
}

#[tokio::test]
async fn oauth_warm_up_admission_is_shared_across_subjects() {
    let private = fixture_oauth_upstream("private", "http://127.0.0.1:9/mcp");
    let (manager, pool) = code_mode_manager_with_upstreams(vec![private.clone()]).await;
    manager
        .seed_config_unchecked_for_tests(GatewayConfig {
            gateway: labby_runtime::gateway_config::GatewayPreferences {
                upstream_discovery_concurrency: Some(1),
                ..Default::default()
            },
            code_mode: CodeModeConfig {
                enabled: true,
                ..CodeModeConfig::default()
            },
            upstream: vec![private.clone()],
            ..GatewayConfig::default()
        })
        .await;
    pool.register_upstream_config_for_tests(&private);

    let subjects: Vec<String> = (0..12).map(|n| format!("subject-{n}")).collect();
    let mut held_locks = Vec::new();
    for subject in &subjects {
        let lock = pool
            .subject_connect_lock_for_tests("private", subject)
            .await;
        held_locks.push(lock.lock_owned().await);
    }

    let requests = subjects.into_iter().map(|subject| {
        let manager = manager.clone();
        async move {
            manager
                .code_mode_catalog_tools(false, None, Some(&subject))
                .await
        }
    });
    let results = futures::future::join_all(requests).await;
    for result in results {
        result.expect("cold subject catalog request stays bounded");
    }
    assert!(
        manager
            .code_mode_warm_up_task_spawns
            .load(Ordering::Relaxed)
            <= 1,
        "distinct subjects must obey configured shared warm-up admission"
    );
    drop(held_locks);
}

#[test]
fn warm_up_timeout_respects_stdio_discovery_budget() {
    let mut stdio = fixture_http_upstream("stdio");
    stdio.command = Some("node".to_string());
    stdio.url = None;
    assert!(
        super::super::code_mode_runtime::code_mode_warm_up_timeout(&stdio, Duration::from_secs(30),)
            >= Duration::from_mins(1)
    );
    assert!(
        super::super::code_mode_runtime::code_mode_warm_up_timeout(&stdio, Duration::from_secs(90),)
            >= Duration::from_secs(90)
    );
}

#[tokio::test]
async fn stalled_oauth_warm_ups_release_admission_for_other_subjects() {
    let private = fixture_oauth_upstream("private", "http://127.0.0.1:9/mcp");
    let (manager, pool) = code_mode_manager_with_upstreams(vec![private.clone()]).await;
    pool.register_upstream_config_for_tests(&private);

    let subjects = ["held-0", "held-1", "held-2", "next"];
    let mut held_locks = Vec::new();
    for subject in subjects {
        let lock = pool
            .subject_connect_lock_for_tests("private", subject)
            .await;
        held_locks.push(lock.lock_owned().await);
    }

    let requests = subjects[..3].iter().map(|subject| {
        let manager = manager.clone();
        async move {
            manager
                .code_mode_catalog_tools(false, None, Some(subject))
                .await
        }
    });
    for result in futures::future::join_all(requests).await {
        result.expect("stalled subject request stays bounded");
    }
    assert_eq!(
        manager
            .code_mode_warm_up_task_spawns
            .load(Ordering::Relaxed),
        3,
        "three held subjects fill background admission"
    );

    tokio::time::sleep(Duration::from_millis(1_200)).await;
    manager
        .code_mode_catalog_tools(false, None, Some("next"))
        .await
        .expect("new subject retries after held warm-ups expire");
    assert_eq!(
        manager
            .code_mode_warm_up_task_spawns
            .load(Ordering::Relaxed),
        4,
        "expired warm-ups release a permit for another subject"
    );
    drop(held_locks);
}

#[tokio::test]
async fn hanging_refresh_does_not_block_a_disjoint_scope() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind hanging upstream fixture");
    let addr = listener.local_addr().expect("listener addr");
    tokio::spawn(async move {
        while let Ok((socket, _)) = listener.accept().await {
            tokio::spawn(async move {
                let _socket = socket;
                tokio::time::sleep(Duration::from_secs(5)).await;
            });
        }
    });
    let mut hanging = fixture_http_upstream("alpha");
    hanging.url = Some(format!("http://{addr}/mcp"));
    let upstreams = vec![hanging, fixture_http_upstream("beta")];
    let (manager, pool) = code_mode_manager_with_upstreams(upstreams.clone()).await;
    manager
        .seed_config_unchecked_for_tests(GatewayConfig {
            code_mode: CodeModeConfig {
                enabled: true,
                timeout_ms: 4_000,
                ..CodeModeConfig::default()
            },
            upstream: upstreams,
            ..GatewayConfig::default()
        })
        .await;
    pool.insert_live_tool_server_for_tests(
        "beta",
        Arc::new(tokio::sync::RwLock::new(vec!["ping".to_string()])),
    )
    .await;

    let first = manager.clone();
    let hanging_refresh = tokio::spawn(async move {
        let alpha = std::collections::BTreeSet::from(["alpha".to_string()]);
        first
            .refresh_code_mode_catalog_allowed(None, None, Some(&alpha))
            .await
    });
    tokio::time::sleep(Duration::from_millis(50)).await;
    let beta = std::collections::BTreeSet::from(["beta".to_string()]);
    tokio::time::timeout(
        Duration::from_secs(1),
        manager.refresh_code_mode_catalog_allowed(None, None, Some(&beta)),
    )
    .await
    .expect("disjoint scope must not wait for alpha")
    .expect("beta refresh succeeds");
    hanging_refresh.abort();
}

#[tokio::test]
async fn completed_probe_is_cached_when_another_probe_times_out() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind hanging upstream fixture");
    let addr = listener.local_addr().expect("listener addr");
    tokio::spawn(async move {
        while let Ok((socket, _)) = listener.accept().await {
            tokio::spawn(async move {
                let _socket = socket;
                tokio::time::sleep(Duration::from_secs(5)).await;
            });
        }
    });
    let mut hanging = fixture_http_upstream("alpha");
    hanging.url = Some(format!("http://{addr}/mcp"));
    let upstreams = vec![hanging, fixture_http_upstream("beta")];
    let (manager, pool) = code_mode_manager_with_upstreams(upstreams.clone()).await;
    manager
        .seed_config_unchecked_for_tests(GatewayConfig {
            code_mode: CodeModeConfig {
                enabled: true,
                timeout_ms: 2_000,
                ..CodeModeConfig::default()
            },
            upstream: upstreams,
            ..GatewayConfig::default()
        })
        .await;
    pool.insert_live_tool_server_for_tests(
        "beta",
        Arc::new(tokio::sync::RwLock::new(vec!["ping".to_string()])),
    )
    .await;

    manager
        .refresh_code_mode_catalog_allowed(None, None, None)
        .await
        .expect("a completed beta probe makes the catalog usable");
    let cache = std::fs::read_to_string(manager.code_mode_catalog_cache_path())
        .expect("completed probe is persisted");
    assert!(
        cache.contains("\"ping\""),
        "cache must contain beta: {cache}"
    );
}

#[tokio::test]
async fn code_mode_host_mcp_refresh_budget_fails_closed_without_a_real_upstream() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind hanging upstream fixture");
    let addr = listener.local_addr().expect("listener addr");
    tokio::spawn(async move {
        while let Ok((socket, _)) = listener.accept().await {
            tokio::spawn(async move {
                let _socket = socket;
                tokio::time::sleep(Duration::from_secs(5)).await;
            });
        }
    });

    let mut hanging = fixture_http_upstream("alpha");
    hanging.url = Some(format!("http://{addr}/mcp"));
    let upstreams = vec![hanging];
    let (manager, _pool) = code_mode_manager_with_upstreams(upstreams.clone()).await;
    manager
        .seed_config_unchecked_for_tests(GatewayConfig {
            gateway: labby_runtime::gateway_config::GatewayPreferences {
                auto_reconnect: true,
                ..Default::default()
            },
            code_mode: CodeModeConfig {
                enabled: true,
                timeout_ms: 2_000,
                ..CodeModeConfig::default()
            },
            upstream: upstreams,
            ..GatewayConfig::default()
        })
        .await;

    let started = std::time::Instant::now();
    let error = CodeModeHost::list_tools(
        &manager,
        &CodeModeCaller::Scoped {
            host_context: Default::default(),
            capabilities: labby_codemode::CodeModeCallerCapabilities {
                can_read: true,
                can_execute: false,
                can_use_snippets: false,
                is_admin: false,
            },
            sub: Some("user-1".to_string()),
        },
        CodeModeSurface::Mcp,
        &ToolScope::default().read_only(),
        false,
        false,
    )
    .await
    .expect_err("builtin-only catalog after refresh timeout must fail closed");

    assert_eq!(error.kind(), "upstream_connect_error");
    assert!(
        error
            .to_string()
            .contains("timed out before any real upstream was usable")
    );
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "fail-closed timeout must still leave the broker execution budget bounded"
    );
}

#[tokio::test]
async fn code_mode_host_blocks_destructive_calls_for_read_only_callers() {
    let (manager, pool) =
        code_mode_manager_with_upstreams(vec![fixture_http_upstream("alpha")]).await;
    let mut entry = healthy_entry_with_tool("alpha", "delete");
    entry
        .tools
        .get_mut("delete")
        .expect("fixture tool")
        .destructive = true;
    pool.insert_entry_for_tests("alpha", entry).await;

    let err = CodeModeHost::call_tool(
        &manager,
        "alpha::delete",
        json!({}),
        &CodeModeCaller::Scoped {
            host_context: Default::default(),
            capabilities: labby_codemode::CodeModeCallerCapabilities::default(),
            sub: Some("user-1".to_string()),
        },
        CodeModeSurface::Mcp,
        &ToolScope::new(Vec::new(), Vec::new()),
        labby_codemode::ExecCtx::none(),
    )
    .await
    .expect_err("read-only caller must not execute destructive tool");

    assert_eq!(err.kind(), "forbidden");
    assert!(err.user_message().contains("alpha::delete"));
}

#[tokio::test]
async fn upstream_named_unraid_is_routed_like_any_other() {
    let (manager, pool) =
        code_mode_manager_with_upstreams(vec![fixture_http_upstream("unraid")]).await;
    let mut entry = healthy_entry_with_tool("unraid", "delete");
    entry
        .tools
        .get_mut("delete")
        .expect("fixture tool")
        .destructive = true;
    pool.insert_entry_for_tests("unraid", entry).await;

    // The upstream's own tool metadata decides, so the call reached it.
    let err = CodeModeHost::call_tool(
        &manager,
        "unraid::delete",
        json!({}),
        &CodeModeCaller::Scoped {
            host_context: Default::default(),
            capabilities: labby_codemode::CodeModeCallerCapabilities::default(),
            sub: Some("user-1".to_string()),
        },
        CodeModeSurface::Mcp,
        &ToolScope::new(Vec::new(), Vec::new()),
        labby_codemode::ExecCtx::none(),
    )
    .await
    .expect_err("read-only caller must not execute destructive tool");

    assert_eq!(err.kind(), "forbidden");
    assert!(err.user_message().contains("unraid::delete"));
}

/// The read-only Code Mode gate rests entirely on the upstream's own
/// `readOnlyHint`; the operator-held `trusted_read_only_tools` allowlist that
/// used to be a second required conjunct is retired. These two tests pin both
/// directions of what is now the only gate, so a future change to it cannot
/// widen read-only execution unnoticed.
#[tokio::test]
async fn code_mode_host_blocks_unannotated_tools_for_read_only_callers() {
    let (manager, pool) =
        code_mode_manager_with_upstreams(vec![fixture_http_upstream("alpha")]).await;
    // Not destructive, and carrying no annotations at all — the ordinary shape
    // of an upstream tool that never declared its safety.
    pool.insert_entry_for_tests("alpha", healthy_entry_with_tool("alpha", "ping"))
        .await;

    // Read-only Code Mode runs (`codemode_read`) are expressed by a read-only
    // scope; the host gate re-checks the live descriptor before dispatch.
    let err = CodeModeHost::call_tool(
        &manager,
        "alpha::ping",
        json!({}),
        &CodeModeCaller::Scoped {
            host_context: Default::default(),
            capabilities: labby_codemode::CodeModeCallerCapabilities::default(),
            sub: Some("user-1".to_string()),
        },
        CodeModeSurface::Mcp,
        &ToolScope::new(Vec::new(), Vec::new()).read_only(),
        labby_codemode::ExecCtx::none(),
    )
    .await
    .expect_err("a read-only caller must not execute an unannotated tool");

    // This must be the read-only gate itself. The fixture upstream has no live
    // peer, so any other outcome (such as `not_connected`) would mean the gate
    // was never reached.
    assert_eq!(
        err.kind(),
        "forbidden",
        "a read-only caller must be denied an unannotated tool, got: {}",
        err.user_message()
    );
}

#[tokio::test]
async fn code_mode_host_admits_annotated_read_only_tools_without_an_operator_allowlist() {
    let (manager, pool) =
        code_mode_manager_with_upstreams(vec![fixture_http_upstream("alpha")]).await;
    let mut entry = healthy_entry_with_tool("alpha", "ping");
    entry
        .tools
        .get_mut("ping")
        .expect("fixture tool")
        .tool
        .annotations = Some(rmcp::model::ToolAnnotations::new().read_only(true));
    pool.insert_entry_for_tests("alpha", entry).await;

    // The fixture upstream is not reachable, so the call still fails — but it
    // must fail past the policy gate, not at it. Nothing here configures a
    // `trusted_read_only_tools` allowlist, which is the point: the annotation
    // alone is now sufficient.
    let outcome = CodeModeHost::call_tool(
        &manager,
        "alpha::ping",
        json!({}),
        &CodeModeCaller::Scoped {
            host_context: Default::default(),
            capabilities: labby_codemode::CodeModeCallerCapabilities::default(),
            sub: Some("user-1".to_string()),
        },
        CodeModeSurface::Mcp,
        &ToolScope::new(Vec::new(), Vec::new()).read_only(),
        labby_codemode::ExecCtx::none(),
    )
    .await;

    // The fixture upstream has no live peer, so a call that clears the
    // read-only gate fails at dispatch with `not_connected`. `forbidden` would
    // mean the gate rejected an annotated read-only tool.
    let err = outcome.expect_err("the fixture upstream has no live peer");
    assert_eq!(
        err.kind(),
        "not_connected",
        "an annotated read-only tool must clear the read-only gate, got: {}",
        err.user_message()
    );
}

#[tokio::test]
async fn mcp_tool_error_result_does_not_poison_upstream_connection_health() {
    let (manager, pool) =
        code_mode_manager_with_upstreams(vec![fixture_http_upstream("unifi")]).await;
    pool.insert_tool_error_server_for_tests("unifi", "controller rejected the request")
        .await;

    let err = manager
        .execute_upstream_tool("unifi", "unifi", json!({}))
        .await
        .expect_err("is_error=true must remain a Code Mode tool error");

    assert_eq!(err.kind(), "tool_error");
    assert_eq!(
        pool.upstream_tool_last_error("unifi").await,
        None,
        "a successful MCP response must not count as a connection-health failure"
    );
}

#[tokio::test]
async fn cortex_exact_schema_rejects_bad_fields_before_upstream_dispatch() {
    // Minimal composed-schema fixture. This test proves the *wiring* facts:
    // a cached upstream inputSchema is enforced before dispatch (invalid_param)
    // and a pre-dispatch failure never touches upstream health. Full keyword
    // regression coverage (the original ~65-line Cortex schema) lives in
    // `labby-codemode`'s `tests_ids_schema.rs`.
    let (manager, pool) =
        code_mode_manager_with_upstreams(vec![fixture_http_upstream("cortex")]).await;
    let schema = json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["action"],
        "properties": {
            "action": { "type": "string" },
            "project": { "type": "string" }
        },
        "oneOf": [
            {
                "properties": { "action": { "const": "project_context" } },
                "required": ["action", "project"]
            }
        ]
    });
    let upstream_name: Arc<str> = Arc::from("cortex");
    let tool = rmcp::model::Tool::new(
        "cortex".to_string(),
        "Cortex action dispatcher",
        Arc::new(serde_json::Map::new()),
    );
    pool.insert_entry_for_tests(
        "cortex",
        fixture_upstream_entry(
            "cortex",
            HashMap::from([(
                "cortex".to_string(),
                UpstreamTool {
                    tool,
                    input_schema: Some(schema.into()),
                    output_schema: None,
                    upstream_name,
                    destructive: false,
                },
            )]),
        ),
    )
    .await;

    for params in [
        // additionalProperties: false rejects the unknown field.
        json!({"action": "project_context", "project": "/repo", "since": "x"}),
        // oneOf requires `project` alongside `project_context`.
        json!({"action": "project_context"}),
    ] {
        let error = CodeModeHost::call_tool(
            &manager,
            "cortex::cortex",
            params,
            &CodeModeCaller::Scoped {
                host_context: Default::default(),
                capabilities: labby_codemode::CodeModeCallerCapabilities::default(),
                sub: Some("user-1".to_string()),
            },
            CodeModeSurface::Mcp,
            &ToolScope::default(),
            labby_codemode::ExecCtx::none(),
        )
        .await
        .expect_err("schema mismatch must fail before the upstream call");
        assert_eq!(error.kind(), "invalid_param");
    }

    assert_eq!(
        pool.upstream_tool_last_error("cortex").await,
        None,
        "pre-dispatch schema failures must not affect upstream health"
    );
}

#[tokio::test]
async fn mcp_invalid_params_map_to_code_mode_invalid_param_without_health_failure() {
    let (manager, pool) =
        code_mode_manager_with_upstreams(vec![fixture_http_upstream("cortex")]).await;
    let message =
        "invalid project_context arguments: unknown field `since`, expected project, tool, limit";
    pool.insert_mcp_error_server_for_tests(
        "cortex",
        rmcp::model::ErrorData::invalid_params(message, None),
    )
    .await;

    let err = manager
        .execute_upstream_tool("cortex", "cortex", json!({}))
        .await
        .expect_err("invalid params must remain a Code Mode caller error");

    match err {
        ToolError::Sdk {
            sdk_kind,
            message: actual,
        } => {
            assert_eq!(sdk_kind, "invalid_param");
            assert_eq!(actual, message);
        }
        other => panic!("expected invalid_param sdk error, got {other:?}"),
    }
    assert_eq!(
        pool.upstream_tool_last_error("cortex").await,
        None,
        "valid MCP errors must not poison upstream health"
    );
    assert!(
        pool.upstream_tool_health("cortex")
            .await
            .expect("health entry")
            .is_routable(),
        "upstream must remain routable after invalid params"
    );
}

#[tokio::test]
async fn palette_catalog_discovers_configured_upstream_tools() {
    let (manager, pool) =
        code_mode_manager_with_upstreams(vec![fixture_http_upstream("alpha")]).await;
    let tools = Arc::new(tokio::sync::RwLock::new(vec!["ping".to_string()]));
    assert!(
        pool.healthy_tools_for_upstream("alpha").await.is_empty(),
        "fixture starts as a lazy-seeded upstream without cached tools"
    );
    pool.insert_live_tool_server_for_tests("alpha", tools).await;

    let catalog = manager
        .palette_catalog(&crate::gateway::palette::PaletteCaller::admin(
            Some("admin"),
            Some("req-1"),
        ))
        .await
        .expect("catalog builds");

    assert_eq!(catalog.entries.len(), 1);
    let crate::gateway::palette::LauncherEntryView::McpTool(entry) = &catalog.entries[0] else {
        panic!("expected mcp tool entry");
    };
    assert_eq!(entry.id, "mcp:alpha::ping");
    assert_eq!(entry.source, "alpha");
    assert_eq!(entry.tool, "ping");
    assert!(
        entry.input_schema.is_none(),
        "catalog rows must not retain exact schemas"
    );
    assert!(!catalog.truncated);
}

#[tokio::test]
async fn palette_catalog_caps_cross_upstream_projection_but_exact_lookup_remains_available() {
    let (manager, pool) = code_mode_manager_with_upstreams(vec![
        fixture_http_upstream("alpha"),
        fixture_http_upstream("beta"),
    ])
    .await;
    for upstream in ["alpha", "beta"] {
        let upstream_name: Arc<str> = Arc::from(upstream);
        let tools = (0..600)
            .map(|index| {
                let name = format!("tool_{index:04}");
                let tool = rmcp::model::Tool::new(
                    name.clone(),
                    "bounded palette fixture",
                    Arc::new(serde_json::Map::new()),
                );
                (
                    name,
                    UpstreamTool {
                        tool,
                        input_schema: Some(json!({"type": "object"}).into()),
                        output_schema: None,
                        upstream_name: Arc::clone(&upstream_name),
                        destructive: false,
                    },
                )
            })
            .collect();
        pool.insert_entry_for_tests(upstream, fixture_upstream_entry(upstream, tools))
            .await;
    }

    let caller = crate::gateway::palette::PaletteCaller::admin(Some("admin"), Some("req-1"));
    let catalog = manager
        .palette_catalog_snapshot(&caller)
        .await
        .expect("bounded catalog");
    assert_eq!(catalog.entries.len(), 1_000);
    assert!(catalog.truncated);
    assert!(catalog.entries.iter().all(|entry| match entry {
        crate::gateway::palette::LauncherEntryView::McpTool(entry) => entry.input_schema.is_none(),
        crate::gateway::palette::LauncherEntryView::LabbyAction(_) => false,
    }));

    let searched = manager
        .palette_catalog_snapshot_matching(
            &caller,
            &crate::gateway::palette::PaletteSearchQuery::new("mcp:beta").expect("valid query"),
        )
        .await
        .expect("query is applied before the cross-upstream cap");
    assert_eq!(searched.entries.len(), 600);
    assert!(!searched.truncated);
    assert!(searched.entries.iter().any(|entry| match entry {
        crate::gateway::palette::LauncherEntryView::McpTool(entry) => {
            entry.id == "mcp:beta::tool_0599"
        }
        crate::gateway::palette::LauncherEntryView::LabbyAction(_) => false,
    }));

    let exact = manager
        .palette_catalog_snapshot_for_tool(&caller, "mcp:beta::tool_0599")
        .await
        .expect("exact lookup outside bounded catalog");
    assert_eq!(exact.entries.len(), 1);
    assert!(!exact.truncated);
}

#[tokio::test]
async fn palette_search_filters_before_single_upstream_catalog_cap() {
    let (manager, pool) =
        code_mode_manager_with_upstreams(vec![fixture_http_upstream("alpha")]).await;
    let upstream_name: Arc<str> = Arc::from("alpha");
    let mut tools = (0..1_100)
        .map(|index| {
            let name = format!("tool_{index:04}");
            let tool = rmcp::model::Tool::new(
                name.clone(),
                "ordinary fixture",
                Arc::new(serde_json::Map::new()),
            );
            (
                name,
                UpstreamTool {
                    tool,
                    input_schema: None,
                    output_schema: None,
                    upstream_name: Arc::clone(&upstream_name),
                    destructive: false,
                },
            )
        })
        .collect::<HashMap<_, _>>();
    let name = "zzzz_unique_match".to_string();
    tools.insert(
        name.clone(),
        UpstreamTool {
            tool: rmcp::model::Tool::new(
                name,
                "ordinary fixture",
                Arc::new(serde_json::Map::new()),
            ),
            input_schema: None,
            output_schema: None,
            upstream_name,
            destructive: false,
        },
    );
    pool.insert_entry_for_tests("alpha", fixture_upstream_entry("alpha", tools))
        .await;

    let searched = manager
        .palette_catalog_snapshot_matching(
            &crate::gateway::palette::PaletteCaller::admin(Some("admin"), Some("req-1")),
            &crate::gateway::palette::PaletteSearchQuery::new("unique_match").expect("valid query"),
        )
        .await
        .expect("search catalog");
    assert_eq!(searched.entries.len(), 1);
    assert!(matches!(
        &searched.entries[0],
        crate::gateway::palette::LauncherEntryView::McpTool(entry)
            if entry.id == "mcp:alpha::zzzz_unique_match"
    ));
}

#[tokio::test]
async fn palette_search_global_cap_keeps_later_exact_match_over_weak_matches() {
    let (manager, pool) = code_mode_manager_with_upstreams(vec![
        fixture_http_upstream("alpha"),
        fixture_http_upstream("beta"),
    ])
    .await;
    let upstream_name: Arc<str> = Arc::from("alpha");
    let weak = (0..1_000)
        .map(|index| {
            let name = format!("weak_{index:04}");
            (
                name.clone(),
                UpstreamTool {
                    tool: rmcp::model::Tool::new(
                        name,
                        "contains needle somewhere",
                        Arc::new(serde_json::Map::new()),
                    ),
                    input_schema: None,
                    output_schema: None,
                    upstream_name: Arc::clone(&upstream_name),
                    destructive: false,
                },
            )
        })
        .collect();
    pool.insert_entry_for_tests("alpha", fixture_upstream_entry("alpha", weak))
        .await;
    pool.insert_entry_for_tests("beta", healthy_entry_with_tool("beta", "needle"))
        .await;

    let searched = manager
        .palette_catalog_snapshot_matching(
            &crate::gateway::palette::PaletteCaller::admin(Some("admin"), Some("req-1")),
            &crate::gateway::palette::PaletteSearchQuery::new("needle").expect("valid query"),
        )
        .await
        .expect("search catalog");
    assert!(searched.entries.iter().any(|entry| matches!(
        entry,
        crate::gateway::palette::LauncherEntryView::McpTool(entry)
            if entry.id == "mcp:beta::needle"
    )));
}

#[tokio::test]
async fn palette_search_reports_truncation_when_global_inspection_budget_is_exhausted() {
    let (manager, pool) = code_mode_manager_with_upstreams(vec![
        fixture_http_upstream("alpha"),
        fixture_http_upstream("beta"),
    ])
    .await;
    for upstream in ["alpha", "beta"] {
        let upstream_name: Arc<str> = Arc::from(upstream);
        let tools = (0..6_000)
            .map(|index| {
                let name = format!("tool_{index:04}");
                (
                    name.clone(),
                    UpstreamTool {
                        tool: rmcp::model::Tool::new(
                            name,
                            "ordinary fixture",
                            Arc::new(serde_json::Map::new()),
                        ),
                        input_schema: None,
                        output_schema: None,
                        upstream_name: Arc::clone(&upstream_name),
                        destructive: false,
                    },
                )
            })
            .collect();
        pool.insert_entry_for_tests(upstream, fixture_upstream_entry(upstream, tools))
            .await;
    }
    let searched = manager
        .palette_catalog_snapshot_matching(
            &crate::gateway::palette::PaletteCaller::admin(Some("admin"), Some("req-1")),
            &crate::gateway::palette::PaletteSearchQuery::new("absent").expect("valid query"),
        )
        .await
        .expect("bounded search");
    assert_eq!(
        searched.entries,
        Vec::<crate::gateway::palette::LauncherEntryView>::new()
    );
    assert!(searched.truncated);
}

#[tokio::test]
async fn palette_search_matches_description_subsequences_before_catalog_cap() {
    let (manager, pool) =
        code_mode_manager_with_upstreams(vec![fixture_http_upstream("alpha")]).await;
    let upstream_name: Arc<str> = Arc::from("alpha");
    let tool = rmcp::model::Tool::new(
        "otherwise_hidden",
        "Deploy Production Safely",
        Arc::new(serde_json::Map::new()),
    );
    pool.insert_entry_for_tests(
        "alpha",
        fixture_upstream_entry(
            "alpha",
            HashMap::from([(
                "otherwise_hidden".to_string(),
                UpstreamTool {
                    tool,
                    input_schema: None,
                    output_schema: None,
                    upstream_name,
                    destructive: false,
                },
            )]),
        ),
    )
    .await;

    let searched = manager
        .palette_catalog_snapshot_matching(
            &crate::gateway::palette::PaletteCaller::admin(Some("admin"), Some("req-1")),
            &crate::gateway::palette::PaletteSearchQuery::new("dps").expect("valid query"),
        )
        .await
        .expect("search catalog");
    assert_eq!(searched.entries.len(), 1);
}

#[tokio::test]
async fn palette_search_scores_only_the_visible_sanitized_description() {
    let (manager, pool) = code_mode_manager_with_upstreams(vec![
        fixture_http_upstream("alpha"),
        fixture_http_upstream("beta"),
    ])
    .await;
    let upstream_name: Arc<str> = Arc::from("alpha");
    let hidden = rmcp::model::Tool::new(
        "hidden",
        format!("{}needle", "x".repeat(512)),
        Arc::new(serde_json::Map::new()),
    );
    pool.insert_entry_for_tests(
        "alpha",
        fixture_upstream_entry(
            "alpha",
            HashMap::from([(
                "hidden".to_string(),
                UpstreamTool {
                    tool: hidden,
                    input_schema: None,
                    output_schema: None,
                    upstream_name,
                    destructive: false,
                },
            )]),
        ),
    )
    .await;
    pool.insert_entry_for_tests("beta", healthy_entry_with_tool("beta", "needle"))
        .await;
    let searched = manager
        .palette_catalog_snapshot_matching(
            &crate::gateway::palette::PaletteCaller::admin(Some("admin"), Some("req-1")),
            &crate::gateway::palette::PaletteSearchQuery::new("needle").expect("valid query"),
        )
        .await
        .expect("search catalog");
    assert_eq!(searched.entries.len(), 1);
    assert!(matches!(
        &searched.entries[0],
        crate::gateway::palette::LauncherEntryView::McpTool(entry)
            if entry.id == "mcp:beta::needle"
    ));
}

#[tokio::test]
async fn palette_search_many_delayed_oauth_upstreams_has_one_bounded_deadline() {
    use labby_auth::upstream::cache::OauthClientCache;
    use labby_auth::upstream::manager::UpstreamOauthManager;
    use std::sync::atomic::{AtomicUsize, Ordering};

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind delayed OAuth fixture");
    let addr = listener.local_addr().expect("listener address");
    let accepted = Arc::new(AtomicUsize::new(0));
    let accepted_for_server = Arc::clone(&accepted);
    let server = tokio::spawn(async move {
        while let Ok((socket, _)) = listener.accept().await {
            accepted_for_server.fetch_add(1, Ordering::SeqCst);
            tokio::spawn(async move {
                let _socket = socket;
                tokio::time::sleep(Duration::from_secs(30)).await;
            });
        }
    });
    let upstreams = (0..32)
        .map(|index| {
            fixture_oauth_upstream(&format!("oauth_{index:02}"), &format!("http://{addr}/mcp"))
        })
        .collect::<Vec<_>>();
    let dir = tempfile::tempdir().expect("tempdir");
    let (sqlite, key, redirect_uri) = fixture_oauth_resources(&dir).await;
    let managers = Arc::new(dashmap::DashMap::new());
    for upstream in &upstreams {
        managers.insert(
            upstream.name.clone(),
            UpstreamOauthManager::new(
                sqlite.clone(),
                key.clone(),
                upstream.clone(),
                redirect_uri.clone(),
            ),
        );
    }
    let cache = OauthClientCache::new(Arc::clone(&managers));
    let runtime = GatewayRuntimeHandle::default();
    let pool = Arc::new(UpstreamPool::new().with_oauth_client_cache(cache.clone()));
    runtime.swap(Some(Arc::clone(&pool))).await;
    let manager = GatewayManager::new(dir.path().join("config.toml"), runtime)
        .with_upstream_oauth_managers(managers)
        .with_oauth_client_cache(cache)
        .with_oauth_resources(sqlite, key, redirect_uri);
    manager
        .seed_config_unchecked_for_tests(GatewayConfig {
            code_mode: CodeModeConfig {
                enabled: true,
                ..CodeModeConfig::default()
            },
            upstream: upstreams.clone(),
            ..GatewayConfig::default()
        })
        .await;
    pool.install_test_subject_tools_for_upstream(
        &upstreams[0],
        "admin",
        vec![rmcp::model::Tool::new(
            "needle",
            "fast OAuth match",
            Arc::new(serde_json::Map::new()),
        )],
    )
    .await;
    let started = std::time::Instant::now();
    let searched = manager
        .palette_catalog_snapshot_matching(
            &crate::gateway::palette::PaletteCaller::admin(Some("admin"), Some("req-1")),
            &crate::gateway::palette::PaletteSearchQuery::new("needle").expect("valid query"),
        )
        .await
        .expect("deadline degrades to a partial catalog");
    let elapsed = started.elapsed();
    server.abort();

    assert!(searched.entries.iter().any(|entry| matches!(
        entry,
        crate::gateway::palette::LauncherEntryView::McpTool(entry)
            if entry.id == "mcp:oauth_00::needle"
    )));
    assert!(
        elapsed < Duration::from_secs(3),
        "many delayed upstreams must share one deadline: {elapsed:?}"
    );
    assert!(
        accepted.load(Ordering::SeqCst) < 32,
        "catalog fanout must bound simultaneous delayed connection work"
    );
}

#[tokio::test]
async fn palette_catalog_scoped_caller_only_sees_allowed_upstreams() {
    let (manager, pool) = code_mode_manager_with_upstreams(vec![
        fixture_http_upstream("alpha"),
        fixture_http_upstream("beta"),
    ])
    .await;
    pool.insert_entry_for_tests("alpha", healthy_entry_with_tool("alpha", "ping"))
        .await;
    pool.insert_entry_for_tests("beta", healthy_entry_with_tool("beta", "search"))
        .await;

    let caller = crate::gateway::palette::PaletteCaller::scoped_read_only(
        Some("user"),
        Some("request-1"),
        vec!["beta".to_string()],
    );
    let catalog = manager
        .palette_catalog(&caller)
        .await
        .expect("scoped palette catalog should build for allowed upstream");

    let ids = catalog
        .entries
        .iter()
        .map(|entry| match entry {
            crate::gateway::palette::LauncherEntryView::McpTool(entry) => entry.id.as_str(),
            crate::gateway::palette::LauncherEntryView::LabbyAction(entry) => entry.id.as_str(),
        })
        .collect::<Vec<_>>();
    assert_eq!(ids, vec!["mcp:beta::search"]);
}

#[tokio::test]
async fn palette_catalog_scope_and_fingerprint_follow_visible_schema() {
    let (manager, pool) = code_mode_manager_with_upstreams(vec![
        fixture_http_upstream("alpha"),
        fixture_http_upstream("beta"),
    ])
    .await;
    pool.insert_entry_for_tests("alpha", healthy_entry_with_tool("alpha", "ping"))
        .await;
    pool.insert_entry_for_tests("beta", healthy_entry_with_tool("beta", "pong"))
        .await;

    let admin = crate::gateway::palette::PaletteCaller::admin(Some("admin"), Some("req-1"));
    let scoped = crate::gateway::palette::PaletteCaller::scoped_read_only(
        Some("user"),
        Some("req-2"),
        vec!["alpha".to_string()],
    );

    let admin_catalog = manager
        .palette_catalog(&admin)
        .await
        .expect("admin catalog");
    let scoped_catalog = manager
        .palette_catalog(&scoped)
        .await
        .expect("scoped catalog");
    assert_eq!(admin_catalog.entries.len(), 2);
    assert_eq!(scoped_catalog.entries.len(), 1);
    assert_ne!(admin_catalog.fingerprint, scoped_catalog.fingerprint);

    let upstream_name: Arc<str> = Arc::from("alpha");
    let tool = rmcp::model::Tool::new(
        "ping".to_string(),
        "changed schema",
        Arc::new(serde_json::Map::new()),
    );
    pool.insert_entry_for_tests(
        "alpha",
        fixture_upstream_entry(
            "alpha",
            HashMap::from([(
                "ping".to_string(),
                UpstreamTool {
                    tool,
                    input_schema: Some(json!({"type": "object", "required": ["q"]}).into()),
                    output_schema: None,
                    upstream_name,
                    destructive: false,
                },
            )]),
        ),
    )
    .await;

    let changed = manager
        .palette_catalog(&scoped)
        .await
        .expect("changed catalog");
    assert_ne!(scoped_catalog.fingerprint, changed.fingerprint);
}

fn palette_contract_hash(
    catalog: &crate::gateway::palette::LauncherCatalogView,
    id: &str,
) -> String {
    catalog
        .entries
        .iter()
        .find_map(|entry| match entry {
            crate::gateway::palette::LauncherEntryView::McpTool(entry) if entry.id == id => {
                Some(entry.contract_hash.clone())
            }
            _ => None,
        })
        .unwrap_or_else(|| panic!("missing palette entry {id}"))
}

#[tokio::test]
async fn palette_execute_binds_oauth_catalog_and_call_to_the_same_subject() {
    let upstream = fixture_oauth_upstream("private", "http://unused.invalid/mcp");
    let (manager, pool) = code_mode_manager_with_pool(upstream.clone()).await;
    let subject_tool = |property: &str| {
        let properties =
            serde_json::Map::from_iter([(property.to_string(), json!({"type": "string"}))]);
        let mut tool = rmcp::model::Tool::new(
            "private_ping".to_string(),
            "private ping",
            Arc::new(serde_json::Map::from_iter([(
                "properties".to_string(),
                serde_json::Value::Object(properties),
            )])),
        );
        tool.annotations = Some(rmcp::model::ToolAnnotations::new().read_only(true));
        tool
    };
    pool.install_test_subject_tools_for_upstream(&upstream, "alice", vec![subject_tool("alice")])
        .await;
    pool.install_test_subject_tools_for_upstream(&upstream, "bob", vec![subject_tool("bob")])
        .await;

    let alice = crate::gateway::palette::PaletteCaller::admin(Some("alice"), Some("req-123"));
    let bob = crate::gateway::palette::PaletteCaller::admin(Some("bob"), Some("req-bob"));
    let alice_catalog = manager
        .palette_catalog(&alice)
        .await
        .expect("alice catalog");
    let bob_catalog = manager.palette_catalog(&bob).await.expect("bob catalog");
    let id = "mcp:private::private_ping";
    let alice_hash = palette_contract_hash(&alice_catalog, id);
    let bob_hash = palette_contract_hash(&bob_catalog, id);
    assert_ne!(
        alice_hash, bob_hash,
        "subject-specific schemas must not cross"
    );

    let response = manager
        .palette_execute(
            &alice,
            crate::gateway::palette::PaletteExecuteRequest {
                id: id.to_string(),
                params: json!({"token": "TOKEN-CANARY"}),
                confirm_destructive: false,
                expected_contract_hash: alice_hash.clone(),
            },
        )
        .await
        .expect("Alice executes against Alice's subject connection");

    assert_eq!(response.receipt.request_id, "req-123");
    assert_eq!(
        serde_json::to_value(&response.receipt).unwrap()["executionMode"],
        "exact"
    );
    assert_eq!(response.receipt.tool_id, id);
    assert_eq!(response.receipt.contract_hash, alice_hash);
    let receipt = serde_json::to_string(&response.receipt).expect("receipt serializes");
    for forbidden in [
        "alice",
        "TOKEN-CANARY",
        "oauth",
        "params",
        "result",
        "llmInvocations",
        "auditId",
    ] {
        assert!(
            !receipt.contains(forbidden),
            "receipt leaked {forbidden}: {receipt}"
        );
    }
}

#[tokio::test]
async fn palette_execute_does_not_reuse_an_invalidated_oauth_subject_connection() {
    let upstream = fixture_oauth_upstream("private", "http://127.0.0.1:9/mcp");
    let (manager, pool) = code_mode_manager_with_pool(upstream.clone()).await;
    let mut tool = rmcp::model::Tool::new(
        "private_ping".to_string(),
        "private ping",
        Arc::new(serde_json::Map::new()),
    );
    tool.annotations = Some(rmcp::model::ToolAnnotations::new().read_only(true));
    pool.install_test_subject_tools_for_upstream(&upstream, "alice", vec![tool])
        .await;
    let alice = crate::gateway::palette::PaletteCaller::admin(Some("alice"), Some("req-revoked"));
    let catalog = manager
        .palette_catalog(&alice)
        .await
        .expect("catalog before revocation");
    let contract_hash = palette_contract_hash(&catalog, "mcp:private::private_ping");

    pool.invalidate_oauth_subject_sessions("private", "alice", "credential revoked")
        .await;
    let error = manager
        .palette_execute(
            &alice,
            crate::gateway::palette::PaletteExecuteRequest {
                id: "mcp:private::private_ping".to_string(),
                params: json!({}),
                expected_contract_hash: contract_hash,
                confirm_destructive: false,
            },
        )
        .await
        .expect_err("revoked subject connection must not be reused");
    assert_eq!(error.kind(), "upstream_connect_error", "{error:?}");
    assert_eq!(error.to_agent_value()["side_effects"], "none_expected");
}

#[tokio::test]
async fn palette_execute_rechecks_the_published_config_after_catalog_preview() {
    let mut upstream = fixture_http_upstream("alpha");
    let (manager, pool) = code_mode_manager_with_pool(upstream.clone()).await;
    pool.insert_entry_for_tests("alpha", healthy_entry_with_tool("alpha", "ping"))
        .await;
    let caller = crate::gateway::palette::PaletteCaller::admin(Some("alice"), Some("req-reload"));
    let catalog = manager
        .palette_catalog(&caller)
        .await
        .expect("catalog before reload");
    let contract_hash = palette_contract_hash(&catalog, "mcp:alpha::ping");

    upstream.priority = 0.0;
    manager
        .seed_config_unchecked_for_tests(GatewayConfig {
            code_mode: CodeModeConfig {
                enabled: true,
                ..CodeModeConfig::default()
            },
            upstream: vec![upstream],
            ..GatewayConfig::default()
        })
        .await;
    let error = manager
        .palette_execute(
            &caller,
            crate::gateway::palette::PaletteExecuteRequest {
                id: "mcp:alpha::ping".to_string(),
                params: json!({}),
                expected_contract_hash: contract_hash,
                confirm_destructive: false,
            },
        )
        .await
        .expect_err("disabled published revision must win over the preview");
    assert_eq!(error.kind(), "not_found");
}

#[tokio::test]
#[expect(
    clippy::await_holding_lock,
    reason = "Serialize tracing capture across awaits on this current-thread test runtime"
)]
async fn palette_execute_fails_closed_when_the_previewed_contract_changes() {
    let (manager, pool) =
        code_mode_manager_with_upstreams(vec![fixture_http_upstream("github")]).await;
    pool.insert_entry_for_tests("github", healthy_entry_with_tool("github", "search_issues"))
        .await;
    let alice = crate::gateway::palette::PaletteCaller::admin(Some("alice"), Some("req-drift"));
    let catalog = manager
        .palette_catalog(&alice)
        .await
        .expect("preview catalog");
    let id = "mcp:github::search_issues";
    let old_hash = palette_contract_hash(&catalog, id);

    let mut changed = pool.healthy_tools_for_upstream("github").await;
    changed[0].input_schema = Some(
        json!({
            "type": "object",
            "properties": {"query": {"type": "string"}}
        })
        .into(),
    );
    pool.insert_entry_for_tests(
        "github",
        fixture_upstream_entry(
            "github",
            HashMap::from([("search_issues".to_string(), changed.remove(0))]),
        ),
    )
    .await;

    let _tracing_lock = crate::test_support::TRACING_TEST_LOCK
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let buffer = crate::test_support::SharedBuf::default();
    let subscriber = tracing_subscriber::registry().with(
        tracing_subscriber::fmt::layer()
            .json()
            .with_writer(buffer.clone())
            .with_ansi(false)
            .without_time(),
    );
    let tracing_guard = tracing::subscriber::set_default(subscriber);
    let error = manager
        .palette_execute(
            &alice,
            crate::gateway::palette::PaletteExecuteRequest {
                id: id.to_string(),
                params: json!({"query": "bug"}),
                expected_contract_hash: old_hash,
                confirm_destructive: false,
            },
        )
        .await
        .expect_err("changed contract must fail closed");
    assert_eq!(error.kind(), "contract_changed");
    drop(tracing_guard);
    let logs = crate::test_support::captured_logs(&buffer);
    assert!(
        !logs.contains("upstream.request"),
        "contract drift dispatched an upstream request: {logs}"
    );
}

#[tokio::test]
async fn palette_execute_rejects_cross_upstream_scope_and_destructive_reclassification() {
    let (manager, pool) = code_mode_manager_with_upstreams(vec![
        fixture_http_upstream("alpha"),
        fixture_http_upstream("beta"),
    ])
    .await;
    pool.insert_entry_for_tests("alpha", healthy_entry_with_tool("alpha", "safe"))
        .await;
    pool.insert_entry_for_tests("beta", healthy_entry_with_tool("beta", "other"))
        .await;
    let caller = crate::gateway::palette::PaletteCaller {
        caller: CodeModeCaller::Scoped {
            host_context: Default::default(),
            capabilities: labby_codemode::CodeModeCallerCapabilities {
                can_read: true,
                can_execute: true,
                can_use_snippets: false,
                is_admin: false,
            },
            sub: Some("alice".to_string()),
        },
        caller_auth: labby_runtime::caller_auth::PropagatedCallerAuth {
            sub: Some("alice".to_string()),
            scopes: vec![
                "mcp:read".to_string(),
                "mcp:write".to_string(),
                "gateway:alpha".to_string(),
            ],
            trusted_local: false,
            access_principal_id: None,
            private_context_token: None,
        },
        scope: ToolScope::scoped_namespaces(vec!["alpha".to_string()], Vec::new()),
        owner: crate::gateway::shared::make_api_runtime_owner(Some("alice"), Some("req-scope")),
        oauth_subject: "alice".to_string(),
    };

    let error = manager
        .palette_execute(
            &caller,
            crate::gateway::palette::PaletteExecuteRequest {
                id: "mcp:beta::other".to_string(),
                params: json!({}),
                expected_contract_hash: "a".repeat(64),
                confirm_destructive: false,
            },
        )
        .await
        .expect_err("cross-upstream call denied");
    assert_eq!(error.kind(), "forbidden");

    let catalog = manager
        .palette_catalog(&caller)
        .await
        .expect("scoped catalog");
    let old_hash = palette_contract_hash(&catalog, "mcp:alpha::safe");
    let mut reclassified = pool.healthy_tools_for_upstream("alpha").await;
    reclassified[0].destructive = true;
    pool.insert_entry_for_tests(
        "alpha",
        fixture_upstream_entry(
            "alpha",
            HashMap::from([("safe".to_string(), reclassified.remove(0))]),
        ),
    )
    .await;
    let error = manager
        .palette_execute(
            &caller,
            crate::gateway::palette::PaletteExecuteRequest {
                id: "mcp:alpha::safe".to_string(),
                params: json!({}),
                expected_contract_hash: old_hash,
                confirm_destructive: true,
            },
        )
        .await
        .expect_err("destructive reclassification is contract drift");
    assert_eq!(error.kind(), "contract_changed");
}

#[tokio::test]
async fn palette_execute_rejects_unknown_hidden_destructive_and_read_only_calls() {
    let mut suppressed = fixture_http_upstream("suppressed");
    suppressed.priority = 0.0;
    let (manager, pool) =
        code_mode_manager_with_upstreams(vec![fixture_http_upstream("alpha"), suppressed]).await;
    pool.insert_entry_for_tests("alpha", healthy_entry_with_tool("alpha", "delete"))
        .await;
    pool.insert_entry_for_tests(
        "suppressed",
        healthy_entry_with_tool("suppressed", "secret"),
    )
    .await;

    let mut destructive = pool.healthy_tools_for_upstream("alpha").await;
    destructive[0].destructive = true;
    pool.insert_entry_for_tests(
        "alpha",
        fixture_upstream_entry(
            "alpha",
            HashMap::from([("delete".to_string(), destructive.remove(0))]),
        ),
    )
    .await;

    let admin = crate::gateway::palette::PaletteCaller::admin(Some("admin"), Some("req-1"));
    let read_only = crate::gateway::palette::PaletteCaller::scoped_read_only(
        Some("user"),
        Some("req-2"),
        vec!["alpha".to_string()],
    );
    let catalog = manager
        .palette_catalog(&admin)
        .await
        .expect("admin catalog");
    let destructive_hash = palette_contract_hash(&catalog, "mcp:alpha::delete");

    let err = manager
        .palette_execute(
            &admin,
            crate::gateway::palette::PaletteExecuteRequest {
                id: "mcp:missing::tool".to_string(),
                params: json!({}),
                confirm_destructive: false,
                expected_contract_hash: "a".repeat(64),
            },
        )
        .await
        .expect_err("unknown id rejected");
    assert_eq!(err.kind(), "not_found");

    let err = manager
        .palette_execute(
            &admin,
            crate::gateway::palette::PaletteExecuteRequest {
                id: "mcp:suppressed::secret".to_string(),
                params: json!({}),
                confirm_destructive: false,
                expected_contract_hash: "a".repeat(64),
            },
        )
        .await
        .expect_err("priority zero hidden");
    assert_eq!(err.kind(), "not_found");

    let err = manager
        .palette_execute(
            &read_only,
            crate::gateway::palette::PaletteExecuteRequest {
                id: "mcp:alpha::delete".to_string(),
                params: json!({}),
                confirm_destructive: true,
                expected_contract_hash: destructive_hash.clone(),
            },
        )
        .await
        .expect_err("read-only rejected");
    assert_eq!(err.kind(), "forbidden");

    let err = manager
        .palette_execute(
            &admin,
            crate::gateway::palette::PaletteExecuteRequest {
                id: "mcp:alpha::delete".to_string(),
                params: json!({}),
                confirm_destructive: false,
                expected_contract_hash: destructive_hash,
            },
        )
        .await
        .expect_err("destructive confirmation required");
    assert_eq!(err.kind(), "confirmation_required");
}

// ── Semantic search (fail-open embedding blend) ──────────────────────────────

#[tokio::test]
async fn semantic_rank_returns_empty_when_unconfigured() {
    let (manager, _pool) = code_mode_manager_with_upstreams(Vec::new()).await;
    let result = manager
        .semantic_rank(
            "hello".to_string(),
            5,
            &[],
            &CodeModeCaller::TrustedLocal,
            CodeModeSurface::Cli,
            &ToolScope::default(),
        )
        .await
        .unwrap();
    assert_eq!(result, Vec::<(String, f32)>::new());
}

#[tokio::test]
async fn semantic_search_cooldown_blocks_immediate_retry_after_failure() {
    let (manager, _pool) = code_mode_manager_with_upstreams(Vec::new()).await;
    manager.record_semantic_search_failure("test failure").await;
    assert!(!manager.semantic_search_available().await);
}

#[tokio::test]
async fn semantic_search_recovery_clears_cooldown() {
    let (manager, _pool) = code_mode_manager_with_upstreams(Vec::new()).await;
    manager.record_semantic_search_failure("test failure").await;
    assert!(!manager.semantic_search_available().await);
    manager.record_semantic_search_recovery().await;
    assert!(manager.semantic_search_available().await);
}

#[tokio::test]
async fn ensure_embeddings_for_fingerprint_is_noop_when_unconfigured() {
    let (manager, _pool) = code_mode_manager_with_upstreams(Vec::new()).await;
    let entries = Vec::new(); // empty catalog — also exercises the cold-start-empty-catalog path
    let result = manager
        .ensure_embeddings_for_fingerprint("some-fingerprint", &entries)
        .await;
    assert!(result.is_empty());
    assert!(
        manager
            .cached_embeddings("some-fingerprint")
            .await
            .is_none()
    );
}

#[tokio::test]
async fn catalog_embeddings_stay_cold_when_semantic_search_unconfigured() {
    let (manager, _pool) = code_mode_manager_with_upstreams(Vec::new()).await;
    // Default config has semantic_search.tei_url = None.
    let render = manager
        .list_tools(
            &CodeModeCaller::TrustedLocal,
            CodeModeSurface::Cli,
            &ToolScope::default(),
            false,
            false,
        )
        .await
        .unwrap();
    // The embedding cache must remain empty — ensure_embeddings_for_fingerprint
    // returns immediately for an unconfigured host.
    assert!(
        manager
            .cached_embeddings(&render.embedding_fingerprint)
            .await
            .is_none()
    );
}

#[tokio::test]
async fn catalog_proxy_source_cache_belongs_to_the_exact_render() {
    let (manager, _pool) = code_mode_manager_with_upstreams(Vec::new()).await;
    let render = manager
        .list_tools(
            &CodeModeCaller::TrustedLocal,
            CodeModeSurface::Cli,
            &ToolScope::default(),
            false,
            false,
        )
        .await
        .unwrap();
    let cache = manager.catalog_proxy_cache(&render).await.unwrap();
    assert!(Arc::ptr_eq(
        &cache,
        &manager.catalog_proxy_cache(&render.clone()).await.unwrap()
    ));
    let mut merged = render.clone();
    merged.entries = Arc::from(vec![labby_codemode::CatalogDescriptor::tool(
        "other", "new", "new", None, None,
    )]);
    assert!(manager.catalog_proxy_cache(&merged).await.is_none());
}

#[tokio::test]
async fn semantic_rank_never_returns_ids_outside_scope_filtered_catalog() {
    // semantic_rank's own internal build_tools_render call uses the SAME
    // `scope` parameter it was given, and its ranking set is additionally
    // filtered with the same shared discovery visibility predicate the
    // sandbox's own discovery catalog uses — so an id excluded by that scope
    // is structurally never present in the vectors handed to
    // `rank_top_k_by_similarity_where` in the first place.
    //
    // This unit test exercises the unconfigured (no TEI) path, which
    // already proves semantic_rank cannot fabricate ids independent of
    // build_tools_render's scope-filtered output regardless of scope — a
    // live, multi-upstream, TEI-backed confirmation of the same invariant
    // is covered by the plan's manual smoke test (Task 7 Step 6).
    let (manager, _pool) = code_mode_manager_with_upstreams(Vec::new()).await;
    let restrictive_scope = ToolScope::scoped_namespaces(vec![], vec![]);
    let result = manager
        .semantic_rank(
            "anything".to_string(),
            5,
            &[],
            &CodeModeCaller::TrustedLocal,
            CodeModeSurface::Cli,
            &restrictive_scope,
        )
        .await
        .unwrap();
    assert_eq!(result, Vec::<(String, f32)>::new());
}
#[tokio::test]
async fn warm_embedding_cache_shares_vectors_without_copying() {
    let (manager, _pool) = code_mode_manager_with_upstreams(Vec::new()).await;
    let mut cfg = manager.code_mode_config().await;
    cfg.semantic_search.tei_url = Some("http://127.0.0.1:1".to_string());
    manager
        .seed_config_unchecked_for_tests(GatewayConfig {
            code_mode: cfg,
            ..GatewayConfig::default()
        })
        .await;
    let vectors: crate::gateway::manager::EmbeddingRows =
        Arc::new(vec![("alpha::ping".into(), Arc::from([0.25, 0.75]))]);
    for fingerprint in ["warm", "other-scope"] {
        manager.code_mode_embedding_cache.lock().await.put(
            ("http://127.0.0.1:1".into(), fingerprint.to_owned()),
            crate::gateway::manager::CachedEmbeddingCorpus {
                rows: vectors.clone(),
                by_text: Default::default(),
                retained_bytes: 8,
            },
        );
    }
    let entries = vec![labby_codemode::CatalogDescriptor::tool(
        "alpha", "ping", "Ping", None, None,
    )];
    let first = manager
        .ensure_embeddings_for_fingerprint("warm", &entries)
        .await;
    let second = manager
        .ensure_embeddings_for_fingerprint("warm", &entries)
        .await;
    assert!(Arc::ptr_eq(&vectors, &first));
    assert!(Arc::ptr_eq(&first, &second));
}

#[tokio::test]
async fn overlapping_embedding_scopes_only_embed_new_text_at_the_same_endpoint() {
    let (manager, _pool) = code_mode_manager_with_upstreams(Vec::new()).await;
    let first = wiremock::MockServer::start().await;
    let second = wiremock::MockServer::start().await;
    for (server, model_value) in [(&first, 1.0), (&second, 2.0)] {
        wiremock::Mock::given(wiremock::matchers::method("GET"))
            .and(wiremock::matchers::path("/info"))
            .respond_with(
                wiremock::ResponseTemplate::new(200)
                    .set_body_json(json!({"max_client_batch_size":128})),
            )
            .mount(server)
            .await;
        wiremock::Mock::given(wiremock::matchers::method("POST"))
            .and(wiremock::matchers::path("/embed"))
            .respond_with(move |request: &wiremock::Request| {
                let body: serde_json::Value = serde_json::from_slice(&request.body).unwrap();
                let count = body["inputs"].as_array().unwrap().len();
                wiremock::ResponseTemplate::new(200).set_body_json(vec![vec![model_value]; count])
            })
            .mount(server)
            .await;
    }
    let entry = |id, text| labby_codemode::CatalogDescriptor::tool("fixture", id, text, None, None);
    let first_entries = [entry("alpha", "shared"), entry("other", "other")];
    let second_entries = [
        entry("beta", "shared"),
        entry("delta", "new"),
        entry("gamma", "shared"),
    ];
    let a = manager
        .ensure_embeddings_at(&first.uri(), "one", &first_entries)
        .await;
    let b = manager
        .ensure_embeddings_at(&first.uri(), "two", &second_entries)
        .await;
    assert_eq!(
        b.iter().map(|(id, _)| id.as_str()).collect::<Vec<_>>(),
        ["fixture::beta", "fixture::delta", "fixture::gamma"]
    );
    assert!(Arc::ptr_eq(&a[0].1, &b[0].1) && Arc::ptr_eq(&b[0].1, &b[2].1));
    let posted: Vec<_> = first
        .received_requests()
        .await
        .unwrap()
        .into_iter()
        .filter(|r| r.url.path() == "/embed")
        .map(|r| serde_json::from_slice::<serde_json::Value>(&r.body).unwrap()["inputs"].clone())
        .collect();
    assert_eq!(posted, [json!(["shared", "other"]), json!(["new"])]);
    // Exercise retained-byte eviction without building a 16 MiB TEI fixture.
    // The oldest entry plus either small corpus is now over the shared limit.
    let oldest = (first.uri(), "one".to_owned());
    manager
        .code_mode_embedding_cache
        .lock()
        .await
        .peek_mut(&oldest)
        .unwrap()
        .retained_bytes = crate::gateway::code_mode::embeddings::TEI_MAX_RESPONSE_BYTES;
    let changed = manager
        .ensure_embeddings_at(&second.uri(), "two", &second_entries)
        .await;
    assert_eq!(changed[0].1.as_ref(), &[2.0]);
    assert!(!Arc::ptr_eq(&b[0].1, &changed[0].1));
    assert!(
        !manager
            .code_mode_embedding_cache
            .lock()
            .await
            .contains(&oldest)
    );
}

#[tokio::test]
async fn slow_embedding_does_not_block_another_fingerprint() {
    let server = wiremock::MockServer::start().await;
    wiremock::Mock::given(wiremock::matchers::method("GET"))
        .and(wiremock::matchers::path("/info"))
        .respond_with(wiremock::ResponseTemplate::new(200).set_body_json(json!({
            "max_client_batch_size": 128
        })))
        .mount(&server)
        .await;
    wiremock::Mock::given(wiremock::matchers::method("POST"))
        .and(wiremock::matchers::path("/embed"))
        .respond_with(|request: &wiremock::Request| {
            let body: serde_json::Value =
                serde_json::from_slice(&request.body).expect("valid TEI request");
            let response = wiremock::ResponseTemplate::new(200).set_body_json(json!([[1.0, 0.0]]));
            if body["inputs"][0] == "slow" {
                response.set_delay(Duration::from_secs(1))
            } else {
                response
            }
        })
        .mount(&server)
        .await;
    let (manager, _pool) = code_mode_manager_with_upstreams(Vec::new()).await;
    let mut cfg = manager.code_mode_config().await;
    cfg.semantic_search.tei_url = Some(server.uri());
    manager
        .seed_config_unchecked_for_tests(GatewayConfig {
            code_mode: cfg,
            ..GatewayConfig::default()
        })
        .await;
    let slow = vec![labby_codemode::CatalogDescriptor::tool(
        "alpha", "slow", "slow", None, None,
    )];
    let fast = vec![labby_codemode::CatalogDescriptor::tool(
        "alpha", "fast", "fast", None, None,
    )];
    let slow_manager = manager.clone();
    let slow_call = tokio::spawn(async move {
        slow_manager
            .ensure_embeddings_for_fingerprint("slow", &slow)
            .await
    });
    tokio::time::sleep(Duration::from_millis(75)).await;
    let fast_vectors = tokio::time::timeout(
        Duration::from_millis(700),
        manager.ensure_embeddings_for_fingerprint("fast", &fast),
    )
    .await
    .expect("unrelated corpus must not wait for slow TEI request");
    assert_eq!(fast_vectors.len(), 1);
    assert_eq!(slow_call.await.expect("slow task joins").len(), 1);
}

#[tokio::test]
async fn slow_single_item_batches_warm_the_corpus_and_bad_cardinality_starts_cooldown() {
    use wiremock::{Mock, MockServer, ResponseTemplate, matchers::path};

    let server = MockServer::start().await;
    Mock::given(path("/corpus/info"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(serde_json::json!({"max_client_batch_size": 1})),
        )
        .mount(&server)
        .await;
    let (manager, _pool) = code_mode_manager_with_upstreams(Vec::new()).await;
    let mut cfg = manager.code_mode_config().await;
    cfg.semantic_search.tei_url = Some(format!("{}/corpus", server.uri()));
    manager
        .seed_config_unchecked_for_tests(GatewayConfig {
            code_mode: cfg,
            ..GatewayConfig::default()
        })
        .await;
    let entries: Vec<_> = (0..96)
        .map(|i| {
            let name = format!("text-{i}");
            labby_codemode::CatalogDescriptor::tool("fixture", &name, &name, None, None)
        })
        .collect();
    {
        let _embed = Mock::given(path("/corpus/embed"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_delay(Duration::from_millis(100))
                    .set_body_json(serde_json::json!([[1.0]])),
            )
            .expect(96)
            .mount_as_scoped(&server)
            .await;
        assert_eq!(
            manager
                .ensure_embeddings_for_fingerprint("warm", &entries)
                .await
                .len(),
            entries.len()
        );
    }
    Mock::given(path("/corpus/embed"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([])))
        .expect(1)
        .mount(&server)
        .await;
    let extra = labby_codemode::CatalogDescriptor::tool("fixture", "extra", "uncached", None, None);
    assert!(
        manager
            .ensure_embeddings_for_fingerprint("bad", &[extra])
            .await
            .is_empty()
    );
    assert!(!manager.semantic_search_available().await);
}

#[tokio::test]
async fn ensure_embeddings_unreachable_tei_fails_open_and_records_cooldown() {
    let (manager, _pool) = code_mode_manager_with_upstreams(Vec::new()).await;
    let mut cfg = manager.code_mode_config().await;
    cfg.semantic_search.tei_url = Some("http://127.0.0.1:1".to_string());
    manager
        .seed_config_unchecked_for_tests(GatewayConfig {
            code_mode: cfg,
            ..GatewayConfig::default()
        })
        .await;
    let entries = vec![labby_codemode::CatalogDescriptor::tool(
        "alpha",
        "ping",
        "Ping the alpha upstream",
        None,
        None,
    )];
    assert!(manager.semantic_search_available().await);
    let result = manager
        .ensure_embeddings_for_fingerprint("fp-test", &entries)
        .await;
    assert!(result.is_empty(), "fail-open returns empty vectors");
    assert!(
        !manager.semantic_search_available().await,
        "failure must start the cooldown"
    );
}

/// A cold HTTP MCP upstream for the one-shot CLI catalog tests: answers the
/// modern lifecycle (`server/discover`), lists one fixed tool, and can delay
/// `tools/list` or `prompts/list` to shape probe timing. Request counters let
/// tests prove cache hits are connect-free.
#[derive(Clone)]
struct OneShotHttpResponder {
    tool: &'static str,
    list_tools_delay: Duration,
    list_prompts_delay: Duration,
    list_tools_requests: Arc<AtomicUsize>,
}

impl OneShotHttpResponder {
    fn new(tool: &'static str, list_tools_delay: Duration) -> Self {
        Self {
            tool,
            list_tools_delay,
            list_prompts_delay: Duration::ZERO,
            list_tools_requests: Arc::default(),
        }
    }

    fn with_prompts_delay(mut self, delay: Duration) -> Self {
        self.list_prompts_delay = delay;
        self
    }

    fn list_tools_requests(&self) -> usize {
        self.list_tools_requests.load(Ordering::SeqCst)
    }
}

impl wiremock::Respond for OneShotHttpResponder {
    fn respond(&self, request: &wiremock::Request) -> wiremock::ResponseTemplate {
        let body: serde_json::Value =
            serde_json::from_slice(&request.body).expect("valid JSON-RPC request");
        let method = body
            .get("method")
            .and_then(serde_json::Value::as_str)
            .expect("JSON-RPC method");
        let id = body.get("id").cloned().unwrap_or(serde_json::Value::Null);
        match method {
            "server/discover" => wiremock::ResponseTemplate::new(200).set_body_json(json!({
                "jsonrpc": "2.0",
                "id": id,
                "result": {
                    "resultType": "complete",
                    "supportedVersions": ["2026-07-28"],
                    "capabilities": {"tools": {}, "prompts": {}},
                    "serverInfo": {"name": "one-shot-fixture", "version": "1.0.0"},
                    "ttlMs": 0,
                    "cacheScope": "private"
                }
            })),
            "notifications/initialized" => wiremock::ResponseTemplate::new(202),
            "tools/list" => {
                self.list_tools_requests.fetch_add(1, Ordering::SeqCst);
                wiremock::ResponseTemplate::new(200)
                    .set_delay(self.list_tools_delay)
                    .set_body_json(json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "result": {"tools": [{
                            "name": self.tool,
                            "description": "one-shot catalog fixture",
                            "inputSchema": {"type": "object"}
                        }]}
                    }))
            }
            "prompts/list" => wiremock::ResponseTemplate::new(200)
                .set_delay(self.list_prompts_delay)
                .set_body_json(json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "result": {"prompts": []}
                })),
            other => wiremock::ResponseTemplate::new(500)
                .set_body_string(format!("unexpected MCP method: {other}")),
        }
    }
}

async fn cold_http_upstream(
    name: &str,
    responder: OneShotHttpResponder,
) -> (wiremock::MockServer, UpstreamConfig) {
    let server = wiremock::MockServer::start().await;
    wiremock::Mock::given(wiremock::matchers::method("POST"))
        .and(wiremock::matchers::path("/mcp"))
        .respond_with(responder)
        .mount(&server)
        .await;
    let mut upstream = fixture_http_upstream(name);
    upstream.url = Some(format!("{}/mcp", server.uri()));
    (server, upstream)
}

/// An upstream that accepts the connection and then refuses the MCP handshake.
///
/// Deliberately not `fixture_http_upstream`'s closed port: a connect to a
/// closed port is refused instantly on Unix but sits in SYN retransmit on
/// Windows, so that upstream can end a run either as a genuine failure or as
/// still in flight. Tests that assert the *failure* arm specifically — as the
/// negative cache must, since only a real failure may be suppressed — need a
/// fixture that fails the same way on every platform. Accepting the connection
/// and answering 500 does that.
async fn refusing_http_upstream(name: &str) -> (wiremock::MockServer, UpstreamConfig) {
    let server = wiremock::MockServer::start().await;
    wiremock::Mock::given(wiremock::matchers::method("POST"))
        .and(wiremock::matchers::path("/mcp"))
        .respond_with(wiremock::ResponseTemplate::new(500))
        .mount(&server)
        .await;
    let mut upstream = fixture_http_upstream(name);
    upstream.url = Some(format!("{}/mcp", server.uri()));
    (server, upstream)
}

/// A socket that accepts and never answers, so a connect stalls until its
/// discovery timeout (far beyond any budget used here).
async fn stalled_http_upstream(name: &str) -> UpstreamConfig {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind stalled upstream fixture");
    let addr = listener.local_addr().expect("listener addr");
    tokio::spawn(async move {
        while let Ok((socket, _)) = listener.accept().await {
            tokio::spawn(async move {
                let _socket = socket;
                tokio::time::sleep(Duration::from_mins(2)).await;
            });
        }
    });
    let mut upstream = fixture_http_upstream(name);
    upstream.url = Some(format!("http://{addr}/mcp"));
    upstream
}

/// A manager with a fresh (cold) pool, the given Code Mode timeout, the
/// one-shot catalog cache redirected to `cache_path`, and the discovery
/// concurrency pinned to the product default of 3 so the tests do not depend
/// on whatever the machine's process default happens to be. (An ambient
/// `LABBY_UPSTREAM_DISCOVERY_CONCURRENCY` still overrides the config value.)
async fn one_shot_manager_at(
    upstreams: Vec<UpstreamConfig>,
    timeout_ms: u64,
    cache_path: PathBuf,
) -> (GatewayManager, Arc<UpstreamPool>) {
    one_shot_manager_with_concurrency(upstreams, timeout_ms, cache_path, 3).await
}

async fn one_shot_manager_with_concurrency(
    upstreams: Vec<UpstreamConfig>,
    timeout_ms: u64,
    cache_path: PathBuf,
    concurrency: usize,
) -> (GatewayManager, Arc<UpstreamPool>) {
    let (mut manager, pool) = code_mode_manager_with_upstreams(upstreams.clone()).await;
    manager
        .seed_config_unchecked_for_tests(GatewayConfig {
            code_mode: CodeModeConfig {
                enabled: true,
                timeout_ms,
                ..CodeModeConfig::default()
            },
            gateway: labby_runtime::gateway_config::GatewayPreferences {
                upstream_discovery_concurrency: Some(concurrency),
                ..labby_runtime::gateway_config::GatewayPreferences::default()
            },
            upstream: upstreams,
            ..GatewayConfig::default()
        })
        .await;
    manager.set_code_mode_catalog_cache_path_for_tests(cache_path);
    (manager, pool)
}

async fn received_request_count(server: &wiremock::MockServer) -> usize {
    server
        .received_requests()
        .await
        .map_or(0, |requests| requests.len())
}

fn tool_ids(tools: &[UpstreamTool]) -> Vec<String> {
    tools
        .iter()
        .map(|tool| format!("{}::{}", tool.upstream_name, tool.tool.name))
        .collect()
}

/// Outer liveness guard for a budget-bounded one-shot catalog call.
///
/// These tests prove that the cold-connect budget, not a per-upstream
/// discovery timeout, is what bounds the wait. The guard therefore has to stay
/// below that discovery timeout — 30s for the stalled HTTP fixtures, since
/// `UpstreamPool::new` uses the 30s `DEFAULT_REQUEST_TIMEOUT` — so a budget
/// that stopped working still fails the test rather than merely running long.
///
/// Within that ceiling it should be as generous as possible: the calls being
/// guarded finish in a few hundred milliseconds, and the guard is not the
/// assertion. The returned catalog and the emitted warning carry the meaning.
/// Earlier values as low as 5s left only a scheduling hiccup of headroom on a
/// loaded machine, which is a flake waiting to happen and already bit the
/// sibling Windows shard once. Note that the margin is not what makes these
/// guards reliable: what did is [`with_captured_logs`] building the guarded
/// future after it holds `TRACING_TEST_LOCK`, so queueing for that lock is no
/// longer charged here. This value is headroom on top of that fix, not a
/// substitute for it.
const BUDGET_GUARD: Duration = Duration::from_secs(20);

/// Run a future while capturing tracing output, returning its result and the
/// captured JSON log lines.
///
/// Takes a closure rather than a future on purpose. `TRACING_TEST_LOCK` is
/// process-wide and is held for the whole captured await, so under `cargo test`
/// — one process for the entire crate — callers queue behind each other for as
/// long as the current holder's call takes. `tokio::time::timeout` computes its
/// deadline eagerly at construction, so building it at the call site would
/// start the clock before this lock is acquired and charge that queue time to
/// the caller's guard, failing it with `Elapsed` without the guarded call ever
/// having been slow. Constructing the future here, after the lock is held,
/// keeps a guard a measure of the call rather than of lock contention.
#[allow(clippy::await_holding_lock)] // TRACING_TEST_LOCK must span the captured await
async fn with_captured_logs<T, F>(build_future: impl FnOnce() -> F) -> (T, String)
where
    F: Future<Output = T>,
{
    let _tracing_lock = crate::test_support::TRACING_TEST_LOCK
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let buffer = crate::test_support::SharedBuf::default();
    let subscriber = tracing_subscriber::registry().with(
        tracing_subscriber::fmt::layer()
            .json()
            .with_writer(buffer.clone())
            .with_ansi(false)
            .without_time(),
    );
    let tracing_guard = tracing::subscriber::set_default(subscriber);
    let output = build_future().await;
    drop(tracing_guard);
    (output, crate::test_support::captured_logs(&buffer))
}

/// The budget warning line, if any, from captured logs.
fn budget_warning(logs: &str) -> Option<&str> {
    logs.lines()
        .find(|line| line.contains("cold-connect budget exhausted"))
}

/// One-shot CLI catalog: dead and stalled upstreams ahead of a genuinely cold
/// healthy one must not starve it. Uncached upstreams are probed concurrently
/// under a budget derived from the Code Mode timeout (half of 6s here), the
/// stalled straggler is named and omitted for this run, and the upstream that
/// completed is persisted so the next run does not pay for it again. Serial
/// probing would first wait out the stalled upstream's 30s discovery timeout,
/// which the 15s guard rejects.
///
/// How the refused upstream is classified is deliberately not asserted: a
/// connect to a closed port is refused immediately on Unix but can stay
/// pending on Windows, so it may end the run either as a failure or as still
/// in flight. Only that it never lands in the catalog or the cache matters
/// here; the failure-reporting path is pinned by
/// `one_shot_cli_catalog_errors_when_every_uncached_upstream_fails_fast`.
#[tokio::test(flavor = "current_thread")]
async fn one_shot_cli_catalog_bounds_cold_connects_and_persists_completed_upstreams() {
    // Keep this process-wide tracing callsite isolated while checking the emitted event.
    if crate::upstream::test_isolation::run(
        "gateway::manager::tests::code_mode::one_shot_cli_catalog_bounds_cold_connects_and_persists_completed_upstreams",
        &[],
    ).await {
        return;
    }
    let stalled = stalled_http_upstream("alpha").await;
    // `fixture_http_upstream` points at 127.0.0.1:9, which nothing listens on.
    let dead = fixture_http_upstream("beta");
    let responder = OneShotHttpResponder::new("ping", Duration::ZERO);
    let (_server, healthy) = cold_http_upstream("omega", responder.clone()).await;
    let cache_dir = tempfile::tempdir().expect("tempdir");
    let cache_path = cache_dir.path().join("codemode-catalog.json");
    let (manager, _pool) = one_shot_manager_at(
        vec![stalled.clone(), dead.clone(), healthy.clone()],
        6_000,
        cache_path.clone(),
    )
    .await;

    let (tools, logs) = with_captured_logs(|| {
        tokio::time::timeout(
            BUDGET_GUARD,
            manager.code_mode_catalog_tools_cached(None, None),
        )
    })
    .await;
    let tools = tools
        .expect("one-shot catalog must not wait out a stalled upstream's discovery timeout")
        .expect("stalled and dead upstreams are omitted from the proxy, not an error");

    assert_eq!(tool_ids(&tools), vec!["omega::ping"]);
    assert_eq!(responder.list_tools_requests(), 1);
    let warning = budget_warning(&logs).expect("the budget cutoff must be logged");
    assert!(
        warning.contains("in_flight_upstreams") && warning.contains("alpha"),
        "the stalled upstream must be named as in flight: {warning}"
    );
    assert!(
        !warning.contains("omega"),
        "a completed upstream is not unfinished: {warning}"
    );

    let cache = catalog_cache::CatalogCache::load_from(&cache_path);
    assert_eq!(
        cache
            .fresh_tools("omega", &catalog_cache::fingerprint(&healthy))
            .map(|tools| tools.len()),
        Some(1),
        "an upstream that completed must be persisted even though another stalled"
    );
    for (name, config) in [("alpha", &stalled), ("beta", &dead)] {
        assert!(
            cache
                .fresh_tools(name, &catalog_cache::fingerprint(config))
                .is_none(),
            "{name} did not connect and must not be cached, so the next run retries it"
        );
    }
}

/// A scoped saved snippet must not wake unrelated upstreams on the one-shot
/// cached catalog path. The live catalog already honors `allowed_upstreams`;
/// this pins the CLI/snippet cache path to the same contract.
#[tokio::test]
async fn one_shot_cli_cached_catalog_honors_allowed_upstreams() {
    let alpha_responder = OneShotHttpResponder::new("ping", Duration::ZERO);
    let omega_responder = OneShotHttpResponder::new("ping", Duration::ZERO);
    let (_alpha_server, alpha) = cold_http_upstream("alpha", alpha_responder.clone()).await;
    let (_omega_server, omega) = cold_http_upstream("omega", omega_responder.clone()).await;
    let cache_dir = tempfile::tempdir().expect("tempdir");
    let (manager, _pool) = one_shot_manager_at(
        vec![alpha, omega],
        4_000,
        cache_dir.path().join("codemode-catalog.json"),
    )
    .await;
    let allowed = std::collections::BTreeSet::from(["omega".to_string()]);

    let tools = manager
        .code_mode_catalog_tools_cached_allowed(None, None, Some(&allowed))
        .await
        .expect("scoped cached catalog");

    assert_eq!(tool_ids(&tools), vec!["omega::ping"]);
    assert_eq!(omega_responder.list_tools_requests(), 1);
    assert_eq!(
        alpha_responder.list_tools_requests(),
        0,
        "unrelated upstream must not be cold-probed for a scoped saved snippet"
    );
}

#[tokio::test]
async fn one_shot_cli_cached_catalog_accepts_explicit_deny_all_scope() {
    let alpha_responder = OneShotHttpResponder::new("ping", Duration::ZERO);
    let (_alpha_server, alpha) = cold_http_upstream("alpha", alpha_responder.clone()).await;
    let cache_dir = tempfile::tempdir().expect("tempdir");
    let (manager, _pool) = one_shot_manager_at(
        vec![alpha],
        4_000,
        cache_dir.path().join("codemode-catalog.json"),
    )
    .await;
    let allowed = std::collections::BTreeSet::new();

    let tools = manager
        .code_mode_catalog_tools_cached_allowed(None, None, Some(&allowed))
        .await
        .expect("deny-all scope needs no upstream catalog");

    assert!(tools.is_empty());
    assert_eq!(
        alpha_responder.list_tools_requests(),
        0,
        "deny-all scope must not probe any upstream"
    );
}

/// Partial means partial, not empty: when the budget ends before any upstream
/// connected and nothing was served from cache, the one-shot catalog is an
/// error naming what was still connecting, never a silently empty proxy.
#[tokio::test]
async fn one_shot_cli_catalog_errors_when_nothing_connects_within_the_budget() {
    let stalled = stalled_http_upstream("alpha").await;
    let cache_dir = tempfile::tempdir().expect("tempdir");
    let (manager, _pool) = one_shot_manager_at(
        vec![stalled],
        400,
        cache_dir.path().join("codemode-catalog.json"),
    )
    .await;

    let error = tokio::time::timeout(
        BUDGET_GUARD,
        manager.code_mode_catalog_tools_cached(None, None),
    )
    .await
    .expect("the budget must bound the wait")
    .expect_err("an empty catalog at the deadline is an error");
    match error {
        ToolError::Sdk { sdk_kind, message } => {
            assert_eq!(sdk_kind, "upstream_connect_error");
            assert!(
                message.contains("still connecting") && message.contains("alpha"),
                "the error must name the stalled upstream: {message}"
            );
        }
        other => panic!("expected upstream_connect_error, got {other:?}"),
    }
}

/// The same rule holds without a deadline: if every uncached upstream fails
/// fast and nothing was cached, the run errors and names each failure, rather
/// than handing the sandbox an empty proxy with exit code 0.
#[tokio::test]
async fn one_shot_cli_catalog_errors_when_every_uncached_upstream_fails_fast() {
    let cache_dir = tempfile::tempdir().expect("tempdir");
    let (manager, _pool) = one_shot_manager_at(
        vec![
            fixture_http_upstream("beta"),
            fixture_http_upstream("gamma"),
        ],
        10_000,
        cache_dir.path().join("codemode-catalog.json"),
    )
    .await;

    let (error, logs) = with_captured_logs(|| {
        tokio::time::timeout(
            BUDGET_GUARD,
            manager.code_mode_catalog_tools_cached(None, None),
        )
    })
    .await;
    let error = error
        .expect("connection refused fails fast")
        .expect_err("all-failed with an empty cache is an error");
    match error {
        ToolError::Sdk { sdk_kind, message } => {
            assert_eq!(sdk_kind, "upstream_connect_error");
            assert!(
                message.contains("beta") && message.contains("gamma"),
                "the error must name every failed upstream: {message}"
            );
        }
        other => panic!("expected upstream_connect_error, got {other:?}"),
    }
    assert_eq!(
        logs.matches("one-shot Code Mode catalog has no usable upstreams")
            .count(),
        1,
        "an all-failed cold catalog must emit one aggregate actionable WARN: {logs}"
    );
    assert!(logs.contains("beta") && logs.contains("gamma"));
}

/// Concurrent probes settle out of order, yet the catalog must follow the
/// configured upstream order; and a fresh process (new manager and pool, same
/// cache file) must serve a fresh cache entry without connecting again.
#[tokio::test]
async fn one_shot_cli_catalog_keeps_config_order_and_serves_repeat_runs_from_cache() {
    let slow = OneShotHttpResponder::new("slow_tool", Duration::from_millis(300));
    let fast = OneShotHttpResponder::new("fast_tool", Duration::ZERO);
    let (_slow_server, zeta) = cold_http_upstream("zeta", slow.clone()).await;
    let (_fast_server, alpha) = cold_http_upstream("alpha", fast.clone()).await;
    let cache_dir = tempfile::tempdir().expect("tempdir");
    let cache_path = cache_dir.path().join("codemode-catalog.json");
    let upstreams = vec![zeta, alpha];

    let (first_manager, _pool) =
        one_shot_manager_at(upstreams.clone(), 10_000, cache_path.clone()).await;
    let first = first_manager
        .code_mode_catalog_tools_cached(None, None)
        .await
        .expect("both cold upstreams connect");
    assert_eq!(
        tool_ids(&first),
        vec!["zeta::slow_tool", "alpha::fast_tool"]
    );
    assert_eq!(slow.list_tools_requests(), 1);
    assert_eq!(fast.list_tools_requests(), 1);

    let slow_requests = received_request_count(&_slow_server).await;
    let fast_requests = received_request_count(&_fast_server).await;

    let (second_manager, _pool) = one_shot_manager_at(upstreams, 10_000, cache_path).await;
    let second = second_manager
        .code_mode_catalog_tools_cached(None, None)
        .await
        .expect("fresh cache entries need no connects");
    assert_eq!(tool_ids(&second), tool_ids(&first));
    assert_eq!(
        slow.list_tools_requests(),
        1,
        "a fresh cache entry must short-circuit without a connect"
    );
    assert_eq!(fast.list_tools_requests(), 1);
    assert_eq!(
        (
            received_request_count(&_slow_server).await,
            received_request_count(&_fast_server).await
        ),
        (slow_requests, fast_requests),
        "a cache hit must send no request at all, not even discovery"
    );
}

/// A cached upstream keeps the run partial rather than failed when a
/// straggler misses the budget: the cached tools are served without a
/// connect and the straggler is named.
#[tokio::test(flavor = "current_thread")]
async fn one_shot_cli_catalog_serves_cached_upstreams_when_a_straggler_misses_the_budget() {
    let responder = OneShotHttpResponder::new("ping", Duration::ZERO);
    let (_server, healthy) = cold_http_upstream("omega", responder.clone()).await;
    let cache_dir = tempfile::tempdir().expect("tempdir");
    let cache_path = cache_dir.path().join("codemode-catalog.json");
    let (warm_manager, _pool) =
        one_shot_manager_at(vec![healthy.clone()], 10_000, cache_path.clone()).await;
    warm_manager
        .code_mode_catalog_tools_cached(None, None)
        .await
        .expect("warm the cache");
    assert_eq!(responder.list_tools_requests(), 1);

    let stalled = stalled_http_upstream("alpha").await;
    let (manager, _pool) = one_shot_manager_at(vec![stalled, healthy], 400, cache_path).await;
    let (tools, logs) = with_captured_logs(|| {
        tokio::time::timeout(
            BUDGET_GUARD,
            manager.code_mode_catalog_tools_cached(None, None),
        )
    })
    .await;
    let tools = tools
        .expect("the budget must bound the wait")
        .expect("a cached upstream keeps the catalog partial, not failed");

    assert_eq!(tool_ids(&tools), vec!["omega::ping"]);
    assert_eq!(
        responder.list_tools_requests(),
        1,
        "the cached upstream must be served without a connect"
    );
    let warning = budget_warning(&logs).expect("the budget cutoff must be logged");
    assert!(
        warning.contains("alpha"),
        "straggler must be named: {warning}"
    );
}

/// An upstream whose tools landed before the budget ended is connected even if
/// the connect's trailing prompt-cache refresh is what the deadline cut off:
/// its tools are served and cached, and nothing is reported as unfinished.
#[tokio::test(flavor = "current_thread")]
async fn one_shot_cli_catalog_keeps_an_upstream_whose_tools_landed_before_the_cutoff() {
    let responder = OneShotHttpResponder::new("ping", Duration::ZERO)
        .with_prompts_delay(Duration::from_mins(2));
    let (_server, mut healthy) = cold_http_upstream("omega", responder).await;
    healthy.proxy_prompts = true;
    let cache_dir = tempfile::tempdir().expect("tempdir");
    let cache_path = cache_dir.path().join("codemode-catalog.json");
    let (manager, _pool) =
        one_shot_manager_at(vec![healthy.clone()], 4_000, cache_path.clone()).await;

    let (tools, logs) = with_captured_logs(|| {
        tokio::time::timeout(
            BUDGET_GUARD,
            manager.code_mode_catalog_tools_cached(None, None),
        )
    })
    .await;
    let tools = tools
        .expect("the budget must bound the wait")
        .expect("tools that landed before the cutoff are served");

    assert_eq!(tool_ids(&tools), vec!["omega::ping"]);
    assert!(
        budget_warning(&logs).is_none(),
        "a harvested upstream is not unfinished: {logs}"
    );
    let cache = catalog_cache::CatalogCache::load_from(&cache_path);
    assert_eq!(
        cache
            .fresh_tools("omega", &catalog_cache::fingerprint(&healthy))
            .map(|tools| tools.len()),
        Some(1)
    );
}

/// OAuth upstreams stay subject-scoped on the one-shot path: with a subject
/// their tools are served from the subject cache, without one they are
/// skipped, and they are never written to the on-disk catalog cache.
#[tokio::test]
async fn one_shot_cli_catalog_keeps_oauth_upstreams_subject_scoped_and_uncached() {
    let upstream = fixture_oauth_upstream("private", "http://unused.invalid/mcp");
    let cache_dir = tempfile::tempdir().expect("tempdir");
    let cache_path = cache_dir.path().join("codemode-catalog.json");
    let (manager, pool) =
        one_shot_manager_at(vec![upstream.clone()], 10_000, cache_path.clone()).await;
    pool.install_test_subject_tools_for_upstream(
        &upstream,
        "alice",
        vec![rmcp::model::Tool::new(
            "private_ping".to_string(),
            "private ping".to_string(),
            Arc::new(serde_json::Map::new()),
        )],
    )
    .await;

    let with_subject = manager
        .code_mode_catalog_tools_cached(None, Some("alice"))
        .await
        .expect("subject-scoped tools are served");
    assert_eq!(tool_ids(&with_subject), vec!["private::private_ping"]);

    let without_subject = manager
        .code_mode_catalog_tools_cached(None, None)
        .await
        .expect("OAuth upstreams are skipped without a subject");
    assert!(without_subject.is_empty());

    let cache = catalog_cache::CatalogCache::load_from(&cache_path);
    assert!(
        cache
            .fresh_tools("private", &catalog_cache::fingerprint(&upstream))
            .is_none(),
        "subject-scoped catalogs must never reach the shared cache"
    );
}

/// Probes that never got a discovery slot are reported as not attempted, not
/// as still connecting: with one slot and a stalled upstream ahead of a
/// healthy one, the healthy one is never contacted and the error says so.
#[tokio::test]
async fn one_shot_cli_catalog_names_unattempted_upstreams_when_stalled_probes_fill_the_slots() {
    let stalled = stalled_http_upstream("alpha").await;
    let responder = OneShotHttpResponder::new("ping", Duration::ZERO);
    let (_server, healthy) = cold_http_upstream("omega", responder.clone()).await;
    let cache_dir = tempfile::tempdir().expect("tempdir");
    let (manager, _pool) = one_shot_manager_with_concurrency(
        vec![stalled, healthy],
        1_000,
        cache_dir.path().join("codemode-catalog.json"),
        1,
    )
    .await;

    let error = tokio::time::timeout(
        BUDGET_GUARD,
        manager.code_mode_catalog_tools_cached(None, None),
    )
    .await
    .expect("the budget must bound the wait")
    .expect_err("nothing connected, so the catalog is an error");
    assert_eq!(responder.list_tools_requests(), 0, "omega never got a slot");
    match error {
        ToolError::Sdk { sdk_kind, message } => {
            assert_eq!(sdk_kind, "upstream_connect_error");
            assert!(
                message.contains("still connecting") && message.contains("alpha"),
                "alpha was in flight: {message}"
            );
            assert!(
                message.contains("not attempted") && message.contains("omega"),
                "omega was never attempted: {message}"
            );
        }
        other => panic!("expected upstream_connect_error, got {other:?}"),
    }
    let second = tokio::time::timeout(
        BUDGET_GUARD,
        manager.code_mode_catalog_tools_cached(None, None),
    )
    .await
    .expect("second bounded run completes")
    .expect("omega gets the next admission turn");
    assert_eq!(tool_ids(&second), vec!["omega::ping"]);
    assert_eq!(responder.list_tools_requests(), 1);
}

/// A fresh cache entry with zero tools (a resource- or prompt-only upstream)
/// still counts as served from cache: a straggler missing the budget leaves
/// the run partial with an empty tool list, not failed.
#[tokio::test(flavor = "current_thread")]
async fn one_shot_cli_catalog_treats_a_cached_zero_tool_upstream_as_served() {
    let quiet = fixture_http_upstream("omega");
    let cache_dir = tempfile::tempdir().expect("tempdir");
    let cache_path = cache_dir.path().join("codemode-catalog.json");
    catalog_cache::merge_and_store(
        cache_path.clone(),
        vec![catalog_cache::CatalogCacheUpdate {
            upstream_name: "omega".to_string(),
            fingerprint: catalog_cache::fingerprint(&quiet),
            tools: Vec::new(),
        }],
        Vec::new(),
    )
    .await;

    let stalled = stalled_http_upstream("alpha").await;
    let (manager, _pool) = one_shot_manager_at(vec![stalled, quiet], 400, cache_path).await;
    let (tools, logs) = with_captured_logs(|| {
        tokio::time::timeout(
            BUDGET_GUARD,
            manager.code_mode_catalog_tools_cached(None, None),
        )
    })
    .await;
    let tools = tools
        .expect("the budget must bound the wait")
        .expect("a cached zero-tool upstream keeps the run partial, not failed");
    assert!(tools.is_empty());
    let warning = budget_warning(&logs).expect("the straggler must be logged");
    assert!(
        warning.contains("alpha"),
        "straggler must be named: {warning}"
    );
}

/// A genuinely failing upstream must not cost a connect on every invocation.
///
/// `fixture_http_upstream` points at the discard port, so the probe fails fast
/// rather than stalling — this is the failure path, distinct from the
/// budget-exhaustion paths, and the only one the negative cache may suppress.
#[tokio::test(flavor = "current_thread")]
async fn a_failed_probe_is_suppressed_on_the_next_one_shot_run() {
    let cache_dir = tempfile::tempdir().expect("tempdir");
    let cache_path = cache_dir.path().join("codemode-catalog.json");

    let (dead_server, dead) = refusing_http_upstream("dead").await;
    let (server, healthy) =
        cold_http_upstream("healthy", OneShotHttpResponder::new("ping", Duration::ZERO)).await;
    let (manager, _pool) =
        one_shot_manager_at(vec![dead.clone(), healthy], 4_000, cache_path.clone()).await;

    let (first, first_logs) =
        with_captured_logs(|| manager.code_mode_catalog_tools_cached(None, None)).await;
    let first = first.expect("first run should serve the healthy upstream");
    assert_eq!(
        first
            .iter()
            .map(|tool| tool.tool.name.as_ref())
            .collect::<Vec<_>>(),
        vec!["ping"]
    );
    assert!(
        first_logs.contains("catalog is partial because upstream probes failed")
            && first_logs.contains("dead"),
        "partial one-shot catalog must emit one actionable failed-upstream warning: {first_logs}"
    );
    assert_eq!(
        first_logs
            .matches("one-shot Code Mode catalog is partial because upstream probes failed")
            .count(),
        1,
        "one failed probe plus one healthy upstream must produce exactly one aggregate warning: {first_logs}"
    );

    // The failure is now on disk, and the healthy upstream is cached, so the
    // second run must reach neither the network nor the dead upstream.
    let cache = catalog_cache::CatalogCache::load_from(&cache_path);
    assert!(
        cache.probe_suppressed("dead", &catalog_cache::fingerprint(&dead)),
        "a failed probe must leave a negative entry"
    );

    let (second, logs) =
        with_captured_logs(|| manager.code_mode_catalog_tools_cached(None, None)).await;
    let second = second.expect("second run should still serve the cached healthy upstream");
    assert_eq!(
        second
            .iter()
            .map(|tool| tool.tool.name.as_ref())
            .collect::<Vec<_>>(),
        vec!["ping"]
    );
    assert!(
        logs.contains("suppressed"),
        "a suppressed upstream must be reported, not silently dropped: {logs}"
    );
    drop(server);
    drop(dead_server);
}

/// Suppression must never be the reason a catalog comes back empty.
#[tokio::test]
async fn an_entirely_suppressed_fleet_is_an_error_not_an_empty_catalog() {
    let cache_dir = tempfile::tempdir().expect("tempdir");
    let cache_path = cache_dir.path().join("codemode-catalog.json");

    let (dead_server, dead) = refusing_http_upstream("dead").await;
    let (manager, _pool) = one_shot_manager_at(vec![dead], 4_000, cache_path.clone()).await;

    manager
        .code_mode_catalog_tools_cached(None, None)
        .await
        .expect_err("a fleet with nothing reachable is already an error");

    let error = manager
        .code_mode_catalog_tools_cached(None, None)
        .await
        .expect_err("suppression must not turn that into a silent empty catalog");
    let message = format!("{error}");
    assert!(
        message.contains("suppressed") && message.contains("dead"),
        "the error must name the suppressed upstream: {message}"
    );
    drop(dead_server);
}

#[tokio::test]
async fn canonical_code_mode_upstream_resolves_separator_and_case_aliases() {
    let (manager, _pool) = code_mode_manager_with_upstreams(vec![
        fixture_http_upstream("claude-macpoo"),
        fixture_http_upstream("github"),
    ])
    .await;
    let scope = ToolScope::default();

    for requested in ["claude-macpoo", "claude_macpoo", "Claude_MacPoo"] {
        assert_eq!(
            manager
                .canonical_code_mode_upstream(requested, &scope)
                .await
                .expect("alias resolves"),
            "claude-macpoo",
            "{requested}"
        );
    }
}

#[tokio::test]
async fn canonical_code_mode_upstream_unknown_name_suggests_similar_upstream() {
    let (manager, _pool) = code_mode_manager_with_upstreams(vec![
        fixture_http_upstream("claude-macpoo"),
        fixture_http_upstream("github"),
    ])
    .await;

    let err = manager
        .canonical_code_mode_upstream("claude-macpo", &ToolScope::default())
        .await
        .expect_err("unknown upstream");

    assert_eq!(err.kind(), "unknown_upstream");
    let message = err.to_string();
    assert!(
        message.contains("Did you mean `claude-macpoo`"),
        "{message}"
    );
    assert!(message.contains("codemode.search()"), "{message}");
}

#[tokio::test]
async fn canonical_code_mode_upstream_suggestions_respect_scope_and_priority() {
    let mut suppressed = fixture_http_upstream("secret-beta");
    suppressed.priority = 0.0;
    let (manager, _pool) = code_mode_manager_with_upstreams(vec![
        fixture_http_upstream("alpha"),
        fixture_http_upstream("scoped-out-beta"),
        suppressed,
    ])
    .await;
    let scope = ToolScope::scoped_namespaces(vec!["alpha".to_string()], Vec::new());

    let err = manager
        .canonical_code_mode_upstream("beta", &scope)
        .await
        .expect_err("unknown upstream");
    let message = err.to_string();
    assert!(!message.contains("secret-beta"), "{message}");
    assert!(!message.contains("scoped-out-beta"), "{message}");
    assert!(message.contains("`alpha`"), "{message}");

    // An exact out-of-scope name is indistinguishable from a missing one.
    let hidden = manager
        .canonical_code_mode_upstream("scoped-out-beta", &scope)
        .await
        .expect_err("out of scope");
    let missing = manager
        .canonical_code_mode_upstream("nothing-here", &scope)
        .await
        .expect_err("missing");
    assert_eq!(hidden.kind(), "unknown_upstream");
    assert_eq!(
        hidden.to_string().replace("scoped-out-beta", "X"),
        missing.to_string().replace("nothing-here", "X")
    );
}

#[tokio::test]
async fn canonical_code_mode_upstream_ignores_out_of_scope_alias_siblings() {
    let (manager, _pool) = code_mode_manager_with_upstreams(vec![
        fixture_http_upstream("foo-bar"),
        fixture_http_upstream("foo_bar"),
    ])
    .await;
    let scope = ToolScope::scoped_namespaces(vec!["foo-bar".to_string()], Vec::new());

    assert_eq!(
        manager
            .canonical_code_mode_upstream("Foo_Bar", &scope)
            .await
            .expect("only the in-scope sibling is a candidate"),
        "foo-bar"
    );
}

#[tokio::test]
async fn canonical_code_mode_upstream_explains_priority_zero_in_scope_upstreams() {
    // A non-positive priority disables routing without removing the upstream,
    // so an in-scope caller must be told that, not "not found".
    let mut suppressed = fixture_http_upstream("claude-macpoo");
    suppressed.priority = 0.0;
    let (manager, _pool) =
        code_mode_manager_with_upstreams(vec![suppressed, fixture_http_upstream("github")]).await;

    let err = manager
        .canonical_code_mode_upstream("claude_macpoo", &ToolScope::default())
        .await
        .expect_err("priority-0 upstream cannot be called");
    assert_eq!(err.kind(), "unavailable");
    assert!(err.to_string().contains("configured but disabled"), "{err}");

    // Out of scope it stays indistinguishable from a name that does not exist.
    let scope = ToolScope::scoped_namespaces(vec!["github".to_string()], Vec::new());
    let hidden = manager
        .canonical_code_mode_upstream("claude_macpoo", &scope)
        .await
        .expect_err("out of scope");
    assert_eq!(hidden.kind(), "unknown_upstream");
    assert!(!hidden.to_string().contains("disabled"), "{hidden}");
}

#[tokio::test]
async fn canonical_code_mode_upstream_explains_disabled_in_scope_upstreams() {
    let mut disabled = fixture_http_upstream("claude-macpoo");
    disabled.enabled = false;
    let (manager, _pool) =
        code_mode_manager_with_upstreams(vec![disabled, fixture_http_upstream("github")]).await;

    let err = manager
        .canonical_code_mode_upstream("claude_macpoo", &ToolScope::default())
        .await
        .expect_err("disabled upstream");
    assert_eq!(err.kind(), "unavailable");
    assert!(err.to_string().contains("configured but disabled"), "{err}");

    // Out of scope, the same disabled upstream is simply unknown.
    let scope = ToolScope::scoped_namespaces(vec!["github".to_string()], Vec::new());
    let err = manager
        .canonical_code_mode_upstream("claude_macpoo", &scope)
        .await
        .expect_err("hidden");
    assert_eq!(err.kind(), "unknown_upstream");
    assert!(!err.to_string().contains("disabled"), "{err}");
}

fn example_entry(upstream: &str, tools: &[(&str, bool)]) -> UpstreamEntry {
    let upstream_name: Arc<str> = Arc::from(upstream);
    let tools = tools
        .iter()
        .map(|(name, read_only)| {
            let mut tool = rmcp::model::Tool::new(
                (*name).to_string(),
                format!("{name} description"),
                Arc::new(serde_json::Map::new()),
            );
            if *read_only {
                tool.annotations = Some(rmcp::model::ToolAnnotations::new().read_only(true));
            }
            (
                (*name).to_string(),
                UpstreamTool {
                    tool,
                    input_schema: None,
                    output_schema: None,
                    upstream_name: Arc::clone(&upstream_name),
                    destructive: false,
                },
            )
        })
        .collect();
    fixture_upstream_entry(upstream, tools)
}

fn names(values: &[&str]) -> std::collections::BTreeSet<String> {
    values.iter().map(|value| (*value).to_string()).collect()
}

#[tokio::test]
async fn code_mode_example_tool_is_sticky_but_drops_tools_no_longer_read_only() {
    let (manager, pool) = code_mode_manager_with_pool(fixture_http_upstream("claude-macpoo")).await;
    let upstreams = names(&["claude-macpoo"]);
    pool.insert_entry_for_tests(
        "claude-macpoo",
        example_entry("claude-macpoo", &[("Read", true)]),
    )
    .await;
    let (_, first) = manager
        .code_mode_example_tool(&upstreams)
        .await
        .expect("example");
    assert_eq!(first.tool(), "Read");

    // A reconnect that adds a smaller-named tool must not change the example:
    // descriptors feed the contract hash and tools/list cursors.
    pool.insert_entry_for_tests(
        "claude-macpoo",
        example_entry("claude-macpoo", &[("Glob", true), ("Read", true)]),
    )
    .await;
    let (_, sticky) = manager
        .code_mode_example_tool(&upstreams)
        .await
        .expect("example");
    assert_eq!(sticky.tool(), "Read");

    // A healthy upstream that no longer has the tool as read-only drops it.
    pool.insert_entry_for_tests(
        "claude-macpoo",
        example_entry("claude-macpoo", &[("Glob", true), ("Read", false)]),
    )
    .await;
    let (_, replaced) = manager
        .code_mode_example_tool(&upstreams)
        .await
        .expect("example");
    assert_eq!(replaced.tool(), "Glob");
}

#[tokio::test]
async fn code_mode_example_tool_only_uses_read_only_tools_and_skips_cold_upstreams() {
    let (manager, pool) = code_mode_manager_with_upstreams(vec![
        fixture_http_upstream("alpha"),
        fixture_http_upstream("beta"),
        fixture_http_upstream("gamma"),
    ])
    .await;
    // alpha: cold. beta: only a mutating tool. gamma: a read-only tool.
    pool.insert_entry_for_tests("beta", example_entry("beta", &[("Bash", false)]))
        .await;
    pool.insert_entry_for_tests("gamma", example_entry("gamma", &[("lookup", true)]))
        .await;

    let (upstream, example) = manager
        .code_mode_example_tool(&names(&["alpha", "beta", "gamma"]))
        .await
        .expect("gamma has a read-only tool");
    assert_eq!((upstream.as_str(), example.tool()), ("gamma", "lookup"));
    assert!(
        manager
            .code_mode_example_tool(&names(&["alpha", "beta"]))
            .await
            .is_none()
    );
}

#[tokio::test]
async fn code_mode_example_tool_resets_when_the_config_generation_changes() {
    let (manager, pool) = code_mode_manager_with_pool(fixture_http_upstream("claude-macpoo")).await;
    let upstreams = names(&["claude-macpoo"]);
    pool.insert_entry_for_tests(
        "claude-macpoo",
        example_entry("claude-macpoo", &[("Read", true)]),
    )
    .await;
    assert_eq!(
        manager
            .code_mode_example_tool(&upstreams)
            .await
            .expect("example")
            .1
            .tool()
            .to_string(),
        "Read"
    );

    pool.insert_entry_for_tests(
        "claude-macpoo",
        example_entry("claude-macpoo", &[("Glob", true), ("Read", true)]),
    )
    .await;
    manager.advance_runtime_config_generation();
    assert_eq!(
        manager
            .code_mode_example_tool(&upstreams)
            .await
            .expect("example")
            .1
            .tool()
            .to_string(),
        "Glob"
    );
}

/// A catalog entry whose connection is gone must not be reported as a missing
/// tool: `not_found` + `rediscover` sends agents back to search, which lists
/// the same tool again, in a loop.
#[tokio::test]
async fn code_mode_host_reports_disconnected_upstream_as_not_connected() {
    let (manager, pool) =
        code_mode_manager_with_upstreams(vec![fixture_http_upstream("claude-macpoo")]).await;
    pool.insert_entry_for_tests(
        "claude-macpoo",
        healthy_entry_with_tool("claude-macpoo", "Bash"),
    )
    .await;

    let err = CodeModeHost::call_tool(
        &manager,
        "claude_macpoo::Bash",
        json!({}),
        &CodeModeCaller::TrustedLocal,
        CodeModeSurface::Mcp,
        &ToolScope::new(Vec::new(), Vec::new()),
        labby_codemode::ExecCtx::none(),
    )
    .await
    .expect_err("the fixture entry has no live peer");

    assert_eq!(err.kind(), "not_connected", "{}", err.user_message());
    let message = err.user_message();
    assert!(message.contains("claude-macpoo"), "{message}");
    assert!(message.contains("not connected"), "{message}");
    assert!(!message.contains("was not found"), "{message}");
    let value = serde_json::to_value(&err).expect("serialize");
    assert_eq!(value["side_effects"], "none_expected", "{value}");
    assert_eq!(value["recovery"]["action"], "retry_later", "{value}");
    assert_eq!(value["recovery"]["same_arguments"], "safe", "{value}");
    let guidance = value["recovery"]["guidance"].as_str().unwrap_or_default();
    assert!(guidance.contains("Nothing was sent"), "{value}");
    assert!(
        !guidance.contains("partial effects"),
        "must not contradict side_effects: {value}"
    );
}

#[tokio::test]
async fn code_mode_example_upstream_does_not_move_when_an_earlier_one_connects() {
    let (manager, pool) = code_mode_manager_with_upstreams(vec![
        fixture_http_upstream("alpha"),
        fixture_http_upstream("gamma"),
    ])
    .await;
    let upstreams = names(&["alpha", "gamma"]);
    pool.insert_entry_for_tests("gamma", example_entry("gamma", &[("lookup", true)]))
        .await;
    let (first, _) = manager
        .code_mode_example_tool(&upstreams)
        .await
        .expect("example");
    assert_eq!(first, "gamma");

    // `alpha` sorts first but connects later; the example must stay on
    // `gamma`, or every connect would republish the descriptor contract.
    pool.insert_entry_for_tests("alpha", example_entry("alpha", &[("read", true)]))
        .await;
    let (after, _) = manager
        .code_mode_example_tool(&upstreams)
        .await
        .expect("example");
    assert_eq!(after, "gamma");

    // A caller that cannot see `gamma` still gets its own stable example.
    let (scoped, _) = manager
        .code_mode_example_tool(&names(&["alpha"]))
        .await
        .expect("example");
    assert_eq!(scoped, "alpha");
}

#[tokio::test]
async fn admin_describe_and_lexical_search_do_not_contact_cold_tei() {
    let tei = wiremock::MockServer::start().await;
    wiremock::Mock::given(wiremock::matchers::method("GET"))
        .and(wiremock::matchers::path("/info"))
        .respond_with(
            wiremock::ResponseTemplate::new(200).set_body_json(json!({"max_client_batch_size":1})),
        )
        .mount(&tei)
        .await;
    wiremock::Mock::given(wiremock::matchers::method("POST"))
        .and(wiremock::matchers::path("/embed"))
        .respond_with(
            wiremock::ResponseTemplate::new(200)
                .set_body_json(json!([[1.0, 0.0]]))
                .set_delay(Duration::from_secs(5)),
        )
        .mount(&tei)
        .await;
    let (manager, pool) = code_mode_manager_with_pool(fixture_http_upstream("alpha")).await;
    pool.insert_entry_for_tests("alpha", healthy_entry_with_tool("alpha", "ping"))
        .await;
    let mut cfg = manager.current_config().await;
    cfg.code_mode.semantic_search.tei_url = Some(tei.uri());
    manager.seed_config_unchecked_for_tests(cfg).await;
    for _ in 0..2 {
        let described = tokio::time::timeout(
            Duration::from_millis(250),
            manager.describe_admin_tool(Some("admin".into()), "alpha::ping"),
        )
        .await
        .expect("descriptor must not wait for optional TEI")
        .unwrap();
        assert_eq!(described.id, "alpha::ping");
        let searched = tokio::time::timeout(
            Duration::from_millis(250),
            manager.search_admin_tools(Some("admin".into()), "alpha ping", 50),
        )
        .await
        .expect("lexical search must not wait for optional TEI")
        .unwrap();
        assert_eq!(searched.results[0].id, "alpha::ping");
    }
    assert!(
        tei.received_requests().await.unwrap().is_empty(),
        "catalog reads must not warm TEI"
    );
}

#[tokio::test]
#[allow(clippy::disallowed_methods)] // fixture constructs an rmcp Tool directly
async fn native_services_stay_listed_when_every_upstream_is_down() {
    use crate::gateway::code_mode::native::CodeModeNativeProvider;
    use rmcp::model::{CallToolRequestParams, CallToolResponse, Tool, ToolAnnotations};
    use std::future::Future;
    use std::pin::Pin;

    struct Native;
    impl CodeModeNativeProvider for Native {
        fn tools<'a>(
            &'a self,
            _: &'a str,
        ) -> Pin<Box<dyn Future<Output = Result<Vec<Tool>, ToolError>> + Send + 'a>> {
            Box::pin(async {
                let schema =
                    json!({"type": "object", "properties": {"action": {"type": "string"}}});
                Ok(vec![
                    Tool::new(
                        "gateway",
                        "Manage gateways",
                        Arc::new(schema.as_object().unwrap().clone()),
                    )
                    .annotate(ToolAnnotations::new().read_only(false).destructive(false)),
                ])
            })
        }
        fn call<'a>(
            &'a self,
            _: &'a str,
            _: CallToolRequestParams,
            _: bool,
            _: Option<labby_codemode::file_handles::RunArtifacts>,
            _: Option<Arc<crate::gateway::code_mode::native::NativeInterception>>,
        ) -> Pin<Box<dyn Future<Output = Result<CallToolResponse, ToolError>> + Send + 'a>>
        {
            Box::pin(async { unreachable!("discovery only") })
        }
    }

    let (manager, _pool) =
        code_mode_manager_with_upstreams(vec![fixture_http_upstream("alpha")]).await;
    let manager = manager.with_code_mode_native_provider(Arc::new(Native));
    let list = |scope: ToolScope| {
        let manager = &manager;
        async move {
            CodeModeHost::list_tools(
                manager,
                &CodeModeCaller::TrustedLocal,
                CodeModeSurface::Mcp,
                &scope,
                false,
                false,
            )
            .await
        }
    };

    let error = list(ToolScope::default())
        .await
        .expect_err("an upstream-only catalog still fails closed");
    assert_eq!(error.kind(), "upstream_connect_error");

    let render = list(ToolScope::default().with_request_native_context(Some("token")))
        .await
        .expect("Labby's own services survive an upstream outage");
    assert!(
        render
            .entries
            .iter()
            .any(|entry| entry.id == "labby::gateway"),
        "{:?}",
        render
            .entries
            .iter()
            .map(|entry| &entry.id)
            .collect::<Vec<_>>()
    );
}

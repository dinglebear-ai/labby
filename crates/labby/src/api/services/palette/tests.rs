#[path = "regressions.rs"]
mod regressions;

use super::{
    LauncherEntryView, append_labby_actions, catalog_fingerprint, entry_id,
    labby_action_contract_hash, labby_action_schema, palette_caller, search_entries,
    stable_json_fingerprint,
};
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use axum::{
    body::Body,
    http::{Request, StatusCode, header},
};
use labby_gateway::gateway::palette::LauncherCatalogView;
#[cfg(feature = "proxy-testkit")]
use labby_gateway::upstream::pool::UpstreamPool;
#[cfg(feature = "proxy-testkit")]
use labby_gateway::upstream::types::{
    SkillExposurePolicy, ToolExposurePolicy, UpstreamEntry, UpstreamHealth, UpstreamTool,
};
use labby_primitives::action::{ActionSpec, ParamSpec};
#[cfg(feature = "proxy-testkit")]
use labby_runtime::gateway_config::UpstreamConfig;
#[cfg(feature = "proxy-testkit")]
use labby_runtime::gateway_config::{CodeModeConfig, GatewayConfig};
use serde_json::{Value, json};
use tower::ServiceExt;

use crate::api::oauth::AuthContext;
use crate::api::router::build_router_with_bearer;
use crate::api::state::AppState;
use crate::dispatch::error::ToolError;
use crate::dispatch::gateway::config_store::test_gateway_manager;
use crate::dispatch::gateway::manager::GatewayRuntimeHandle;
use crate::registry::{RegisteredService, ToolRegistry, build_default_registry};

const TEST_ACTION_PARAMS: &[ParamSpec] = &[ParamSpec {
    name: "name",
    ty: "string",
    required: true,
    description: "Name to echo",
}];

const TEST_ACTIONS: &[ActionSpec] = &[
    ActionSpec {
        name: "echo.run",
        description: "Echo params",
        destructive: false,
        requires_admin: false,
        params: TEST_ACTION_PARAMS,
        returns: "object",
        output_schema: None,
    },
    ActionSpec {
        name: "admin.run",
        description: "Admin echo",
        destructive: false,
        requires_admin: true,
        params: &[],
        returns: "object",
        output_schema: None,
    },
];

fn echo_dispatch(
    _action: String,
    params: Value,
) -> Pin<Box<dyn Future<Output = Result<Value, ToolError>> + Send>> {
    Box::pin(async move { Ok(params) })
}

fn test_registry() -> ToolRegistry {
    let mut registry = ToolRegistry::new();
    registry.register(RegisteredService::bootstrap_operator(
        "demo",
        "Demo service",
        "Test",
        TEST_ACTIONS,
        echo_dispatch,
    ));
    registry
}

#[test]
fn palette_caller_carries_real_mcp_scopes_and_exact_upstream_grants() {
    let auth = AuthContext {
        sub: "alice".to_string(),
        actor_key: None,
        scopes: vec![
            "mcp:read".to_string(),
            "mcp:write".to_string(),
            "gateway:alpha".to_string(),
        ],
        issuer: "test".to_string(),
        via_session: false,
        csrf_token: None,
        email: None,
    };
    let caller = palette_caller(Some(&auth), Some("req-scopes")).expect("scoped caller");

    assert!(caller.caller.can_read());
    assert!(caller.caller.can_execute());
    assert_eq!(caller.caller_auth.scopes, auth.scopes);
    assert!(
        !caller
            .caller_auth
            .scopes
            .iter()
            .any(|scope| scope == "lab" || scope == "lab:admin")
    );
    let allowed = caller.scope.allowed_namespaces().expect("exact scope");
    assert!(allowed.contains("alpha"));
    assert!(
        !allowed.contains("beta"),
        "cross-upstream access stays denied"
    );
}

#[test]
fn palette_caller_requires_read_to_browse_and_write_plus_upstream_to_execute() {
    let caller = |scopes: &[&str]| {
        let auth = AuthContext {
            sub: "alice".to_string(),
            actor_key: None,
            scopes: scopes.iter().map(|scope| (*scope).to_string()).collect(),
            issuer: "test".to_string(),
            via_session: false,
            csrf_token: None,
            email: None,
        };
        palette_caller(Some(&auth), None).expect("authenticated caller")
    };

    let browse = caller(&["mcp:read", "gateway:alpha"]);
    assert!(browse.caller.can_read());
    assert!(!browse.caller.can_execute());

    let execute = caller(&["mcp:write", "gateway:alpha"]);
    assert!(!execute.caller.can_read());
    assert!(execute.caller.can_execute());

    let unscoped_write = caller(&["mcp:write"]);
    assert!(!unscoped_write.caller.can_execute());
}

#[cfg(feature = "proxy-testkit")]
fn test_upstream_config(name: &str) -> UpstreamConfig {
    UpstreamConfig {
        secret_env: Default::default(),
        display_name: None,
        lifecycle: None,
        enabled: true,
        name: name.to_string(),
        url: None,
        transport: None,
        socket_path: None,
        headers: Default::default(),
        headers_env: Default::default(),
        agent_host_url: None,
        bearer_token_env: None,
        command: Some("true".to_string()),
        args: Vec::new(),
        env: Default::default(),
        proxy_resources: false,
        proxy_prompts: false,
        expose_tools: None,
        expose_resources: None,
        expose_prompts: None,
        proxy_skills: false,
        proxy_apps: false,
        share_with_members: false,
        expose_skills: None,
        code_mode_hint: None,
        oauth: None,
        imported_from: None,
        priority: 1.0,
    }
}

#[cfg(feature = "proxy-testkit")]
fn healthy_upstream_entry(upstream: &str, tool_name: &str) -> UpstreamEntry {
    healthy_upstream_entry_with_schema(upstream, tool_name, None)
}

#[cfg(feature = "proxy-testkit")]
fn healthy_upstream_entry_with_schema(
    upstream: &str,
    tool_name: &str,
    input_schema: Option<Value>,
) -> UpstreamEntry {
    let upstream_name: Arc<str> = Arc::from(upstream);
    let tool = rmcp::model::Tool::new(
        tool_name.to_string(),
        format!("{tool_name} description"),
        Arc::new(serde_json::Map::new()),
    );
    UpstreamEntry {
        name: Arc::clone(&upstream_name),
        tools: std::collections::HashMap::from([(
            tool_name.to_string(),
            UpstreamTool {
                tool,
                input_schema: input_schema.map(Arc::new),
                output_schema: None,
                upstream_name,
                destructive: false,
            },
        )]),
        exposure_policy: ToolExposurePolicy::All,
        resource_exposure_policy: ToolExposurePolicy::All,
        prompt_exposure_policy: ToolExposurePolicy::All,
        skill_exposure_policy: SkillExposurePolicy::all(),
        proxy_skills: false,
        proxy_apps: false,
        supports_skills: None,
        extensions: None,
        proxy_resources: false,
        prompt_count: 0,
        resource_count: 0,
        skill_count: 0,
        skill_names: Vec::new(),
        prompt_names: Vec::new(),
        resource_uris: Vec::new(),
        tool_health: UpstreamHealth::Healthy,
        prompt_health: UpstreamHealth::Healthy,
        resource_health: UpstreamHealth::Healthy,
        skill_health: UpstreamHealth::Healthy,
        tool_unhealthy_since: None,
        prompt_unhealthy_since: None,
        resource_unhealthy_since: None,
        skill_unhealthy_since: None,
        tool_last_error: None,
        prompt_last_error: None,
        resource_last_error: None,
        skill_last_error: None,
    }
}

#[tokio::test]
async fn palette_routes_not_mounted_without_api_auth() {
    let manager = Arc::new(test_gateway_manager(
        std::env::temp_dir().join("palette-no-auth.toml"),
        GatewayRuntimeHandle::default(),
    ));
    let state = AppState::from_registry(build_default_registry()).with_gateway_manager(manager);
    let app = build_router_with_bearer(state, None, None);

    let response = app
        .oneshot(
            Request::builder()
                .uri("/v1/palette/catalog")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn palette_routes_not_mounted_without_gateway_manager() {
    let state = AppState::from_registry(build_default_registry());
    let app = build_router_with_bearer(state, Some("test-token".into()), None);

    let response = app
        .oneshot(
            Request::builder()
                .uri("/v1/palette/catalog")
                .header(header::AUTHORIZATION, "Bearer test-token")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn palette_catalog_requires_authenticated_request() {
    let manager = Arc::new(test_gateway_manager(
        std::env::temp_dir().join("palette-auth.toml"),
        GatewayRuntimeHandle::default(),
    ));
    let state = AppState::from_registry(build_default_registry()).with_gateway_manager(manager);
    let app = build_router_with_bearer(state, Some("test-token".into()), None);

    let response = app
        .oneshot(
            Request::builder()
                .uri("/v1/palette/catalog")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn palette_catalog_returns_catalog_for_static_bearer_admin() {
    let manager = Arc::new(test_gateway_manager(
        std::env::temp_dir().join("palette-ok.toml"),
        GatewayRuntimeHandle::default(),
    ));
    let state = AppState::from_registry(build_default_registry()).with_gateway_manager(manager);
    let app = build_router_with_bearer(state, Some("test-token".into()), None);

    let response = app
        .oneshot(
            Request::builder()
                .uri("/v1/palette/catalog")
                .header(header::AUTHORIZATION, "Bearer test-token")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::OK);
    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    let value: Value = serde_json::from_slice(&body).unwrap();
    assert!(value.get("fingerprint").is_some());
    assert!(value.get("entries").and_then(Value::as_array).is_some());
}

#[tokio::test]
async fn palette_catalog_includes_labby_registry_actions() {
    let manager = Arc::new(test_gateway_manager(
        std::env::temp_dir().join("palette-labby-catalog.toml"),
        GatewayRuntimeHandle::default(),
    ));
    let state = AppState::from_registry(test_registry()).with_gateway_manager(manager);
    let app = build_router_with_bearer(state, Some("test-token".into()), None);

    let response = app
        .oneshot(
            Request::builder()
                .uri("/v1/palette/catalog")
                .header(header::AUTHORIZATION, "Bearer test-token")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::OK);
    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    let value: Value = serde_json::from_slice(&body).unwrap();
    let entries = value["entries"].as_array().unwrap();
    let entry = entries
        .iter()
        .find(|entry| entry["id"] == "labby:demo::echo.run")
        .expect("labby action should be present");
    assert_eq!(entry["kind"], "labbyAction");
    assert!(entry.get("inputSchema").is_none() || entry["inputSchema"].is_null());
    assert!(entry["schemaFingerprint"].as_str().is_some());
}

#[cfg(feature = "skills")]
#[test]
fn palette_projects_authenticated_artifact_management_actions() {
    let actions = super::palette_actions("artifacts", crate::dispatch::artifacts::ACTIONS);

    assert!(
        actions
            .iter()
            .any(|action| action.name == "artifacts.import")
    );
    assert!(
        actions
            .iter()
            .any(|action| action.name == "artifacts.activate")
    );
    assert_eq!(
        actions.iter().map(|action| action.name).collect::<Vec<_>>(),
        crate::dispatch::skills::api_actions()
            .iter()
            .map(|action| action.name)
            .collect::<Vec<_>>(),
        "the palette must use the authenticated API contract, not the compatibility-only registry slice"
    );
}

#[cfg(feature = "skills")]
#[tokio::test]
async fn palette_execute_routes_artifact_import_through_authenticated_api_dispatch() {
    let manager = Arc::new(test_gateway_manager(
        std::env::temp_dir().join("palette-skill-import.toml"),
        GatewayRuntimeHandle::default(),
    ));
    let state = AppState::from_registry(build_default_registry()).with_gateway_manager(manager);
    let app = build_router_with_bearer(state, Some("test-token".into()), None);

    let catalog_response = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/v1/palette/catalog")
                .header(header::AUTHORIZATION, "Bearer test-token")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let catalog_body = axum::body::to_bytes(catalog_response.into_body(), usize::MAX)
        .await
        .unwrap();
    let catalog: Value = serde_json::from_slice(&catalog_body).unwrap();
    let contract_hash = catalog["entries"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["id"] == "labby:artifacts::artifacts.import")
        .and_then(|entry| entry["contractHash"].as_str())
        .expect("Artifact import should be discoverable");

    let response = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/v1/palette/execute")
                .header(header::AUTHORIZATION, "Bearer test-token")
                .header("x-labby-project-id", "team-project")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({
                        "id": "labby:artifacts::artifacts.import",
                        "params": {
                            "source": {"kind": "repository", "skill_uri": "skill://library/demo"},
                            "expected_library_version": 0,
                            "idempotency_key": "palette-import-1"
                        },
                        "expectedContractHash": contract_hash,
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    let error: Value = serde_json::from_slice(&body).unwrap();

    assert_eq!(error["kind"], "service_unavailable");
}

// `insert_entry_for_test` lives behind labby-gateway's `testkit` feature,
// which `proxy-testkit` is the documented switch for. Gating here keeps the
// gateway crate out of the ordinary slice builds the feature contract isolates.
#[cfg(feature = "proxy-testkit")]
#[tokio::test]
async fn palette_catalog_includes_configured_upstream_mcp_tools() {
    let runtime = GatewayRuntimeHandle::default();
    let pool = Arc::new(UpstreamPool::new());
    runtime.swap(Some(Arc::clone(&pool))).await;
    let manager = test_gateway_manager(
        std::env::temp_dir().join("palette-upstream-catalog.toml"),
        runtime,
    );
    manager
        .seed_config_unchecked_for_tests(GatewayConfig {
            code_mode: CodeModeConfig {
                enabled: true,
                ..CodeModeConfig::default()
            },
            upstream: vec![test_upstream_config("github")],
            ..GatewayConfig::default()
        })
        .await;
    pool.insert_entry_for_test("github", healthy_upstream_entry("github", "search_repos"))
        .await;

    let state = AppState::from_registry(test_registry()).with_gateway_manager(Arc::new(manager));
    let app = build_router_with_bearer(state, Some("test-token".into()), None);

    let response = app
        .oneshot(
            Request::builder()
                .uri("/v1/palette/catalog")
                .header(header::AUTHORIZATION, "Bearer test-token")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::OK);
    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    let value: Value = serde_json::from_slice(&body).unwrap();
    let entries = value["entries"].as_array().unwrap();
    assert!(
        entries
            .iter()
            .any(|entry| entry["id"] == "labby:demo::echo.run"),
        "first-party Labby actions should remain in the launcher catalog"
    );
    let upstream = entries
        .iter()
        .find(|entry| entry["id"] == "mcp:github::search_repos")
        .expect("configured upstream MCP tool should be present");
    assert_eq!(upstream["kind"], "mcpTool");
    assert_eq!(upstream["source"], "github");
    assert!(upstream.get("inputSchema").is_none() || upstream["inputSchema"].is_null());
}

// `insert_entry_for_test` lives behind labby-gateway's `testkit` feature,
// which `proxy-testkit` is the documented switch for. Gating here keeps the
// gateway crate out of the ordinary slice builds the feature contract isolates.
#[cfg(feature = "proxy-testkit")]
#[tokio::test]
async fn palette_schema_returns_lazy_labby_and_upstream_schemas() {
    let runtime = GatewayRuntimeHandle::default();
    let pool = Arc::new(UpstreamPool::new());
    runtime.swap(Some(Arc::clone(&pool))).await;
    let manager = test_gateway_manager(std::env::temp_dir().join("palette-schema.toml"), runtime);
    manager
        .seed_config_unchecked_for_tests(GatewayConfig {
            code_mode: CodeModeConfig {
                enabled: true,
                ..CodeModeConfig::default()
            },
            upstream: vec![test_upstream_config("github")],
            ..GatewayConfig::default()
        })
        .await;
    pool.insert_entry_for_test(
        "github",
        healthy_upstream_entry_with_schema(
            "github",
            "search_repos",
            Some(json!({
                "type": "object",
                "properties": { "q": { "type": "string" } },
                "required": ["q"]
            })),
        ),
    )
    .await;

    let state = AppState::from_registry(test_registry()).with_gateway_manager(Arc::new(manager));
    let app = build_router_with_bearer(state, Some("test-token".into()), None);

    let labby = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/v1/palette/schema?id=labby:demo::echo.run")
                .header(header::AUTHORIZATION, "Bearer test-token")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(labby.status(), StatusCode::OK);
    let body = axum::body::to_bytes(labby.into_body(), usize::MAX)
        .await
        .unwrap();
    let value: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(value["inputSchema"]["required"][0], "name");

    let upstream = app
        .oneshot(
            Request::builder()
                .uri("/v1/palette/schema?id=mcp:github::search_repos")
                .header(header::AUTHORIZATION, "Bearer test-token")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(upstream.status(), StatusCode::OK);
    let body = axum::body::to_bytes(upstream.into_body(), usize::MAX)
        .await
        .unwrap();
    let value: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(value["inputSchema"]["required"][0], "q");
}

// `insert_entry_for_test` lives behind labby-gateway's `testkit` feature,
// which `proxy-testkit` is the documented switch for. Gating here keeps the
// gateway crate out of the ordinary slice builds the feature contract isolates.
#[cfg(feature = "proxy-testkit")]
#[tokio::test]
async fn palette_descriptor_returns_the_bounded_live_mcp_contract() {
    let runtime = GatewayRuntimeHandle::default();
    let pool = Arc::new(UpstreamPool::new());
    runtime.swap(Some(Arc::clone(&pool))).await;
    let manager = test_gateway_manager(
        std::env::temp_dir().join("palette-descriptor.toml"),
        runtime,
    );
    manager
        .seed_config_unchecked_for_tests(GatewayConfig {
            code_mode: CodeModeConfig {
                enabled: true,
                ..CodeModeConfig::default()
            },
            upstream: vec![test_upstream_config("github")],
            ..GatewayConfig::default()
        })
        .await;
    pool.insert_entry_for_test(
        "github",
        healthy_upstream_entry_with_schema(
            "github",
            "search_repos",
            Some(json!({
                "type": "object",
                "properties": {"q": {"type": "string"}},
                "required": ["q"]
            })),
        ),
    )
    .await;

    let state = AppState::from_registry(test_registry()).with_gateway_manager(Arc::new(manager));
    let app = build_router_with_bearer(state, Some("test-token".into()), None);
    let response = app
        .oneshot(
            Request::builder()
                .uri("/v1/palette/descriptor?id=mcp:github::search_repos")
                .header(header::AUTHORIZATION, "Bearer test-token")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    let value: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(value["contractVersion"], 1);
    assert_eq!(value["id"], "mcp:github::search_repos");
    assert_eq!(value["upstream"], "github");
    assert_eq!(value["tool"], "search_repos");
    assert_eq!(value["inputSchema"]["required"][0], "q");
    assert_eq!(value["destructive"], false);
    assert_eq!(value["contractHash"].as_str().unwrap().len(), 64);
    assert!(
        value["catalogRevision"]
            .as_str()
            .unwrap()
            .starts_with("pool:")
    );
}

#[tokio::test]
async fn palette_catalog_has_private_cache_headers_and_304() {
    let manager = Arc::new(test_gateway_manager(
        std::env::temp_dir().join("palette-cache.toml"),
        GatewayRuntimeHandle::default(),
    ));
    let state = AppState::from_registry(test_registry()).with_gateway_manager(manager);
    let app = build_router_with_bearer(state, Some("test-token".into()), None);

    let first = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/v1/palette/catalog")
                .header(header::AUTHORIZATION, "Bearer test-token")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(first.status(), StatusCode::OK);
    let etag = first.headers().get(header::ETAG).cloned().expect("etag");
    let cache_control = first
        .headers()
        .get(header::CACHE_CONTROL)
        .and_then(|value| value.to_str().ok())
        .unwrap();
    assert!(cache_control.contains("private"));
    assert!(cache_control.contains("stale-while-revalidate"));

    let second = app
        .oneshot(
            Request::builder()
                .uri("/v1/palette/catalog")
                .header(header::AUTHORIZATION, "Bearer test-token")
                .header(header::IF_NONE_MATCH, etag)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(second.status(), StatusCode::NOT_MODIFIED);
}

// `insert_entry_for_test` lives behind labby-gateway's `testkit` feature,
// which `proxy-testkit` is the documented switch for. Gating here keeps the
// gateway crate out of the ordinary slice builds the feature contract isolates.
#[cfg(feature = "proxy-testkit")]
#[tokio::test]
async fn palette_catalog_filters_disabled_and_priority_zero_upstreams() {
    let runtime = GatewayRuntimeHandle::default();
    let pool = Arc::new(UpstreamPool::new());
    runtime.swap(Some(Arc::clone(&pool))).await;
    let manager = test_gateway_manager(
        std::env::temp_dir().join("palette-filtered-upstreams.toml"),
        runtime,
    );
    let mut disabled = test_upstream_config("disabled");
    disabled.enabled = false;
    let mut hidden = test_upstream_config("hidden");
    hidden.priority = 0.0;
    manager
        .seed_config_unchecked_for_tests(GatewayConfig {
            code_mode: CodeModeConfig {
                enabled: true,
                ..CodeModeConfig::default()
            },
            upstream: vec![disabled, hidden, test_upstream_config("visible")],
            ..GatewayConfig::default()
        })
        .await;
    pool.insert_entry_for_test("disabled", healthy_upstream_entry("disabled", "tool"))
        .await;
    pool.insert_entry_for_test("hidden", healthy_upstream_entry("hidden", "tool"))
        .await;
    pool.insert_entry_for_test("visible", healthy_upstream_entry("visible", "tool"))
        .await;

    let state = AppState::from_registry(test_registry()).with_gateway_manager(Arc::new(manager));
    let app = build_router_with_bearer(state, Some("test-token".into()), None);
    let response = app
        .oneshot(
            Request::builder()
                .uri("/v1/palette/catalog")
                .header(header::AUTHORIZATION, "Bearer test-token")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    let value: Value = serde_json::from_slice(&body).unwrap();
    let entries = value["entries"].as_array().unwrap();
    assert!(
        entries
            .iter()
            .any(|entry| entry["id"] == "mcp:visible::tool")
    );
    assert!(
        !entries
            .iter()
            .any(|entry| entry["id"] == "mcp:hidden::tool")
    );
    assert!(
        !entries
            .iter()
            .any(|entry| entry["id"] == "mcp:disabled::tool")
    );
}

#[tokio::test]
async fn palette_search_filters_and_ranks_launcher_entries() {
    let manager = Arc::new(test_gateway_manager(
        std::env::temp_dir().join("palette-search.toml"),
        GatewayRuntimeHandle::default(),
    ));
    let state = AppState::from_registry(test_registry()).with_gateway_manager(manager);
    let app = build_router_with_bearer(state, Some("test-token".into()), None);
    let response = app
        .oneshot(
            Request::builder()
                .uri("/v1/palette/search?q=echo.run&limit=5")
                .header(header::AUTHORIZATION, "Bearer test-token")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::OK);
    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    let value: Value = serde_json::from_slice(&body).unwrap();
    let entries = value["entries"].as_array().unwrap();
    assert_eq!(entries[0]["id"], "labby:demo::echo.run");
    assert!(
        !entries
            .iter()
            .any(|entry| entry["id"] == "labby:demo::admin.run")
    );
    assert!(entries.len() <= 5);
}

#[test]
fn exact_launcher_queries_require_complete_namespaced_ids() {
    assert!(super::exact_launcher_query("mcp:github::ping", "mcp:"));
    assert!(super::exact_launcher_query("MCP:github::ping", "mcp:"));
    assert!(super::exact_launcher_query(
        "labby:demo::echo.run",
        "labby:"
    ));
    for query in [
        "ping",
        "github::ping",
        "mcp:github",
        "mcp:::ping",
        "mcp:github::",
        "MCP:github::",
        "mcp:github::ping::extra",
        "MCP:github::ping::extra",
    ] {
        assert!(!super::exact_launcher_query(query, "mcp:"), "{query}");
    }
}

#[tokio::test]
async fn exact_labby_search_preserves_read_and_admin_filters() {
    for (scopes, id, expected_count, forbidden) in [
        (vec!["mcp:read"], "labby:demo::echo.run", 1, false),
        (vec!["mcp:read"], "labby:demo::admin.run", 0, false),
        (vec!["mcp:read"], "labby:demo::missing", 0, false),
        (vec!["mcp:read"], "labby:Demo::Echo.run", 0, false),
        (vec!["mcp:read"], "LABBY:demo::echo.run", 0, false),
        (vec!["mcp:write"], "labby:demo::echo.run", 0, true),
        (vec!["mcp:write"], "mcp:github::ping", 0, true),
    ] {
        let auth = AuthContext {
            sub: "alice".to_string(),
            actor_key: None,
            scopes: scopes.into_iter().map(str::to_string).collect(),
            issuer: "test".to_string(),
            via_session: false,
            csrf_token: None,
            email: None,
        };
        // No gateway manager: a local action must not hydrate gateway catalogs.
        let response = super::search(
            axum::extract::State(AppState::from_registry(test_registry())),
            axum::http::HeaderMap::new(),
            Some(axum::Extension(auth)),
            super::Query(super::SearchQuery {
                q: id.to_string(),
                limit: 0,
            }),
        )
        .await;
        if forbidden {
            assert_eq!(response.unwrap_err().body()["kind"], "forbidden");
        } else {
            let response = response.unwrap();
            let body = axum::body::to_bytes(response.into_body(), 8_192)
                .await
                .unwrap();
            let body: Value = serde_json::from_slice(&body).unwrap();
            assert_eq!(body["entries"].as_array().unwrap().len(), expected_count);
        }
    }
}

#[cfg(feature = "proxy-testkit")]
#[tokio::test]
async fn exact_search_uses_only_selected_snapshot_entries_with_code_mode_disabled() {
    let directory = tempfile::tempdir().unwrap();
    let runtime = GatewayRuntimeHandle::default();
    let pool = Arc::new(UpstreamPool::new());
    runtime.swap(Some(Arc::clone(&pool))).await;
    let manager = test_gateway_manager(directory.path().join("gateway.toml"), runtime);
    let mut disabled = test_upstream_config("disabled");
    disabled.enabled = false;
    let mut hidden = test_upstream_config("hidden");
    hidden.priority = 0.0;
    manager
        .seed_config_unchecked_for_tests(GatewayConfig {
            code_mode: CodeModeConfig {
                enabled: false,
                ..CodeModeConfig::default()
            },
            upstream: vec![
                test_upstream_config("github"),
                test_upstream_config("unrelated"),
                disabled,
                hidden,
            ],
            ..GatewayConfig::default()
        })
        .await;
    let mut selected =
        healthy_upstream_entry_with_schema("github", "ping", Some(json!({"type":"object"})));
    let poison = healthy_upstream_entry_with_schema(
        "github",
        "poison",
        Some(json!({"description":"x".repeat(70_000)})),
    );
    selected.tools.extend(poison.tools);
    pool.insert_entry_for_test("github", selected).await;
    pool.insert_entry_for_test(
        "unrelated",
        healthy_upstream_entry_with_schema(
            "unrelated",
            "poison",
            Some(json!({"description":"x".repeat(70_000)})),
        ),
    )
    .await;
    pool.insert_entry_for_test("disabled", healthy_upstream_entry("disabled", "ping"))
        .await;
    pool.insert_entry_for_test("hidden", healthy_upstream_entry("hidden", "ping"))
        .await;
    let state = AppState::from_registry(test_registry()).with_gateway_manager(Arc::new(manager));
    for (granted, expected_count) in [("github", 1), ("unrelated", 0)] {
        let auth = AuthContext {
            sub: "alice".to_string(),
            actor_key: None,
            scopes: vec!["mcp:read".to_string(), format!("gateway:{granted}")],
            issuer: "test".to_string(),
            via_session: false,
            csrf_token: None,
            email: None,
        };
        let response = super::search(
            axum::extract::State(state.clone()),
            axum::http::HeaderMap::new(),
            Some(axum::Extension(auth)),
            super::Query(super::SearchQuery {
                q: "mcp:github::ping".to_string(),
                limit: 1,
            }),
        )
        .await
        .unwrap();
        let body = axum::body::to_bytes(response.into_body(), 8_192)
            .await
            .unwrap();
        let body: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(body["entries"].as_array().unwrap().len(), expected_count);
    }
    let app = build_router_with_bearer(state, Some("test-token".into()), None);

    for (id, expected_count) in [
        ("mcp:github::ping", 1),
        ("mcp:GitHub::Ping", 0),
        ("MCP:github::ping", 0),
        ("labby:demo::echo.run", 1),
        ("mcp:github::missing", 0),
        ("mcp:unknown::ping", 0),
        ("mcp:disabled::ping", 0),
        ("mcp:hidden::ping", 0),
    ] {
        let uri = format!("/v1/palette/search?q={id}&limit=0");
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri(&uri)
                    .header(header::AUTHORIZATION, "Bearer test-token")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK, "{id}");
        let etag = response.headers()[header::ETAG].clone();
        let body = axum::body::to_bytes(response.into_body(), 8_192)
            .await
            .unwrap();
        let body: Value = serde_json::from_slice(&body).unwrap();
        let entries = body["entries"].as_array().unwrap();
        assert_eq!(entries.len(), expected_count, "{id}");
        if let Some(entry) = entries.first() {
            assert_eq!(entry["id"], id);
            assert_eq!(entry.get("inputSchema"), Some(&Value::Null));
            assert_eq!(entry["contractHash"].as_str().unwrap().len(), 64);
            assert_eq!(entry["schemaFingerprint"].as_str().unwrap().len(), 64);
        }
        let cached = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri(&uri)
                    .header(header::AUTHORIZATION, "Bearer test-token")
                    .header(header::IF_NONE_MATCH, etag)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(cached.status(), StatusCode::NOT_MODIFIED);
    }
    let unauthorized = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/v1/palette/search?q=mcp:github::ping")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(unauthorized.status(), StatusCode::UNAUTHORIZED);
    // A fuzzy search still inspects every matching snapshot entry and detects
    // the poison schemas, proving exact searches above did not process them.
    let full = app
        .oneshot(
            Request::builder()
                .uri("/v1/palette/search?q=poison")
                .header(header::AUTHORIZATION, "Bearer test-token")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_ne!(full.status(), StatusCode::OK);
    let body = axum::body::to_bytes(full.into_body(), 8_192).await.unwrap();
    let body: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(body["kind"], "descriptor_unsupported");
}

#[test]
fn palette_search_ranks_case_insensitive_partial_mcp_tool_matches() {
    let (entries, truncated) = search_entries(
        vec![
            LauncherEntryView::McpTool(labby_gateway::gateway::palette::McpToolLauncherEntry {
                id: "mcp:github::list_issues".to_string(),
                label: "list_issues".to_string(),
                description: "List repository issues".to_string(),
                source: "github".to_string(),
                destructive: false,
                input_schema: None,
                schema_fingerprint: None,
                contract_hash: "a".repeat(64),
                upstream: "github".to_string(),
                tool: "list_issues".to_string(),
            }),
            LauncherEntryView::McpTool(labby_gateway::gateway::palette::McpToolLauncherEntry {
                id: "mcp:github::search_repos".to_string(),
                label: "search_repos".to_string(),
                description: "Search repositories".to_string(),
                source: "github".to_string(),
                destructive: false,
                input_schema: None,
                schema_fingerprint: None,
                contract_hash: "b".repeat(64),
                upstream: "github".to_string(),
                tool: "search_repos".to_string(),
            }),
        ],
        "SeArCh",
        10,
    );

    assert_eq!(entry_id(&entries[0]), "mcp:github::search_repos");
    assert_eq!(entries.len(), 1);
    assert!(!truncated, "filtering alone must not imply truncation");

    let (_, truncated) = search_entries(vec![entries[0].clone(), entries[0].clone()], "", 1);
    assert!(truncated);
}

#[test]
fn palette_catalog_fingerprint_changes_when_visible_metadata_changes() {
    let mut entry = labby_gateway::gateway::palette::McpToolLauncherEntry {
        id: "mcp:github::search_repos".to_string(),
        label: "search_repos".to_string(),
        description: "Search repositories".to_string(),
        source: "github".to_string(),
        destructive: false,
        input_schema: None,
        schema_fingerprint: None,
        contract_hash: "a".repeat(64),
        upstream: "github".to_string(),
        tool: "search_repos".to_string(),
    };
    let first = catalog_fingerprint(&[LauncherEntryView::McpTool(entry.clone())]);
    entry.description = "Search GitHub repositories".to_string();
    let second = catalog_fingerprint(&[LauncherEntryView::McpTool(entry)]);

    assert_ne!(first, second);
}

#[tokio::test]
async fn palette_execute_dispatches_labby_registry_action() {
    let manager = Arc::new(test_gateway_manager(
        std::env::temp_dir().join("palette-labby-execute.toml"),
        GatewayRuntimeHandle::default(),
    ));
    let state = AppState::from_registry(test_registry()).with_gateway_manager(manager);
    let app = build_router_with_bearer(state, Some("test-token".into()), None);
    let catalog_response = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/v1/palette/catalog")
                .header(header::AUTHORIZATION, "Bearer test-token")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(catalog_response.status(), StatusCode::OK);
    let catalog_body = axum::body::to_bytes(catalog_response.into_body(), usize::MAX)
        .await
        .unwrap();
    let catalog: Value = serde_json::from_slice(&catalog_body).unwrap();
    let contract_hash = catalog["entries"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["id"] == "labby:demo::echo.run")
        .and_then(|entry| entry["contractHash"].as_str())
        .expect("Labby action catalog contract hash")
        .to_string();

    let response = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/v1/palette/execute")
                .header(header::AUTHORIZATION, "Bearer test-token")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({
                        "id": "labby:demo::echo.run",
                        "params": {"name": "labby"},
                        "expectedContractHash": contract_hash,
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::OK);
    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    let value: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(value["id"], "labby:demo::echo.run");
    assert_eq!(value["result"]["name"], "labby");
    assert_eq!(value["receipt"]["contractHash"], contract_hash);
    assert_eq!(value["receipt"]["executionMode"], "labby_action");
    assert!(value["receipt"].get("llmInvocations").is_none());
    assert!(value["receipt"].get("auditId").is_none());
}

/// The palette is one more way to the same actions, not a way around who may
/// use them.
#[tokio::test]
async fn palette_execute_runs_snippet_actions_as_the_caller() {
    let home = tempfile::tempdir().unwrap();
    let _home = crate::dispatch::helpers::TestLabHomeGuard::set(home.path().to_path_buf());
    let manager = Arc::new(test_gateway_manager(
        home.path().join("palette-snippets.toml"),
        GatewayRuntimeHandle::default(),
    ));
    let state = AppState::from_registry(build_default_registry()).with_gateway_manager(manager);
    let body = "async () => ({ ok: true })";
    let create = |extra: Value| {
        let mut params = json!({"name": "from-palette", "body": body});
        params
            .as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        params
    };
    let saved = home.path().join("snippets/from-palette.md");
    let outcome = |status: StatusCode| (status, saved.exists());
    for (scope, action, params, expected) in [
        (
            "lab:read",
            "snippets.create",
            create(json!({})),
            (StatusCode::FORBIDDEN, false),
        ),
        (
            "lab:read",
            "snippets.exec",
            json!({"name": "inline", "body": body}),
            (StatusCode::FORBIDDEN, false),
        ),
        (
            "lab",
            "snippets.create",
            create(json!({"force": true})),
            (StatusCode::FORBIDDEN, false),
        ),
        (
            "lab",
            "snippets.create",
            create(json!({"shadow_builtin": true})),
            (StatusCode::FORBIDDEN, false),
        ),
        (
            "lab",
            "snippets.create",
            create(json!({})),
            (StatusCode::OK, true),
        ),
        (
            "lab:admin",
            "snippets.create",
            create(json!({"force": true})),
            (StatusCode::OK, true),
        ),
        ("lab", "snippets.list", json!({}), (StatusCode::OK, true)),
        (
            "lab:admin",
            "snippets.list",
            json!({}),
            (StatusCode::OK, true),
        ),
    ] {
        let auth = AuthContext {
            sub: "user".to_string(),
            actor_key: None,
            scopes: vec![scope.to_string()],
            issuer: "test".to_string(),
            via_session: false,
            csrf_token: None,
            email: None,
        };
        let id = format!("labby:snippets::{action}");
        let spec = crate::dispatch::snippets::ACTIONS
            .iter()
            .find(|spec| spec.name == action)
            .unwrap();
        let fingerprint = labby_action_schema(spec)
            .as_ref()
            .map(stable_json_fingerprint);
        let request = json!({
            "id": id,
            "params": params,
            "expectedContractHash": labby_action_contract_hash(&id, spec, fingerprint.as_deref()),
            "confirmDestructive": true,
        });
        let app = super::routes(state.clone())
            .router
            .layer(axum::Extension(auth))
            .with_state(state.clone());
        let response = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/execute")
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(request.to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        let status = response.status();
        let answer = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        assert_eq!(
            outcome(status),
            expected,
            "{scope} {action}: {}",
            String::from_utf8_lossy(&answer)
        );
        if action == "snippets.list" {
            let body: Value = serde_json::from_slice(&answer).unwrap();
            let items = body["result"]["snippets"].as_array().unwrap();
            assert_eq!(
                items.iter().any(|item| item["name"] == "from-palette"),
                scope == "lab:admin"
            );
        }
    }
}

#[tokio::test]
async fn palette_execute_validates_labby_action_params() {
    let manager = Arc::new(test_gateway_manager(
        std::env::temp_dir().join("palette-labby-validate.toml"),
        GatewayRuntimeHandle::default(),
    ));
    let state = AppState::from_registry(test_registry()).with_gateway_manager(manager);
    let app = build_router_with_bearer(state, Some("test-token".into()), None);
    let input_schema = labby_action_schema(&TEST_ACTIONS[0]);
    let schema_fingerprint = input_schema.as_ref().map(stable_json_fingerprint);
    let contract_hash = labby_action_contract_hash(
        "labby:demo::echo.run",
        &TEST_ACTIONS[0],
        schema_fingerprint.as_deref(),
    );

    let response = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/v1/palette/execute")
                .header(header::AUTHORIZATION, "Bearer test-token")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({
                        "id": "labby:demo::echo.run",
                        "params": {},
                        "expectedContractHash": contract_hash,
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    let value: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(value["kind"], "missing_param");
    assert!(value.get("receipt").is_none());
}

#[tokio::test]
async fn palette_execute_rejects_a_stale_labby_action_contract() {
    let manager = Arc::new(test_gateway_manager(
        std::env::temp_dir().join("palette-labby-stale.toml"),
        GatewayRuntimeHandle::default(),
    ));
    let state = AppState::from_registry(test_registry()).with_gateway_manager(manager);
    let app = build_router_with_bearer(state, Some("test-token".into()), None);

    let response = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/v1/palette/execute")
                .header(header::AUTHORIZATION, "Bearer test-token")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({
                        "id": "labby:demo::echo.run",
                        "params": {"name": "must-not-dispatch"},
                        "expectedContractHash": "a".repeat(64),
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::CONFLICT);
    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    let value: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(value["kind"], "contract_changed");
    assert!(value.get("receipt").is_none());
}

#[tokio::test]
async fn palette_catalog_hides_admin_labby_actions_from_non_admin_callers() {
    let state = AppState::from_registry(test_registry());
    let auth = AuthContext {
        sub: "user".to_string(),
        actor_key: None,
        scopes: vec!["lab:read".to_string()],
        issuer: "test".to_string(),
        via_session: false,
        csrf_token: None,
        email: None,
    };
    let mut catalog = LauncherCatalogView {
        fingerprint: String::new(),
        entries: Vec::new(),
        truncated: false,
    };
    append_labby_actions(&mut catalog, &state, Some(&auth));

    assert!(
        catalog
            .entries
            .iter()
            .any(|entry| entry_id(entry) == "labby:demo::echo.run")
    );
    assert!(
        !catalog
            .entries
            .iter()
            .any(|entry| entry_id(entry) == "labby:demo::admin.run")
    );
}

#[tokio::test]
async fn palette_catalog_does_not_expose_retired_setup_plugin_lifecycle_actions() {
    let state = AppState::from_registry(build_default_registry());
    let auth = AuthContext {
        sub: "admin".to_string(),
        actor_key: None,
        scopes: vec!["lab:read".to_string(), "lab:admin".to_string()],
        issuer: "test".to_string(),
        via_session: false,
        csrf_token: None,
        email: None,
    };
    let mut catalog = LauncherCatalogView {
        fingerprint: String::new(),
        entries: Vec::new(),
        truncated: false,
    };
    append_labby_actions(&mut catalog, &state, Some(&auth));

    assert!(
        catalog
            .entries
            .iter()
            .any(|entry| entry_id(entry) == "labby:setup::state")
    );
    assert!(
        !catalog
            .entries
            .iter()
            .any(|entry| entry_id(entry) == "labby:setup::plugin.install")
    );
}

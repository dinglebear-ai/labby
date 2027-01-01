#![allow(clippy::disallowed_methods)] // test fixtures construct upstream Tool values directly
//! Shared fixtures for the `GatewayManager` test suite. The tests themselves
//! live in the `tests/` child modules, split by concern; each child does
//! `use super::*;` to inherit these fixtures and imports.

use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use base64::Engine as _;
use labby_auth::sqlite::SqliteStore;
use rmcp::transport::{AuthClient, AuthorizationManager};

use crate::gateway::config_store::{GatewayConfigStore, StoreFuture};
use crate::gateway::discovery::DiscoveredServer;
use crate::upstream::pool::UpstreamPool;
use crate::upstream::types::{
    SkillExposurePolicy, ToolExposurePolicy, UpstreamEntry, UpstreamHealth, UpstreamTool,
};
use labby_auth::upstream::encryption::{EncryptionKey, load_key};
use labby_runtime::gateway_config::{
    CodeModeConfig, GatewayConfig, ImportSource, ProtectedMcpRouteConfig, ResolvedPublicUrls,
    UpstreamConfig, UpstreamOauthConfig, UpstreamOauthMode, UpstreamOauthRegistration,
};

use super::{GatewayManager, GatewayRuntimeHandle};

mod cleanup;
mod code_mode;
mod code_mode_checks;
mod code_mode_mcp_helpers;
mod config_ops;
mod enrichment;
mod imports;
mod inspection;
mod labels;
mod lifecycle;
mod linked;
mod oauth;
mod publication;
mod recovery;
mod secret_env;
mod tool_discovery;
mod views;

/// Shared test stub registry knowing a single `deploy` service. The host's real
/// default-registry builder lives in `lab`, not `labby-gateway`; manager tests that
/// need `deploy` to be a registered/known service (quarantine retention, surface
/// gating, MCP action-policy enforcement) inject this so the registry seam
/// resolves `deploy` instead of the default `EmptyServiceRegistry`.
struct DeployKnownRegistry;

struct SlowPersistStore {
    calls: Arc<AtomicUsize>,
    delay: Duration,
}

struct FaultAfterPersistStore {
    path: PathBuf,
    fail_next: std::sync::atomic::AtomicBool,
    process_code_mode_enabled: std::sync::atomic::AtomicBool,
}

struct PauseAfterPersistStore {
    path: PathBuf,
    persisted: Arc<(std::sync::Mutex<bool>, std::sync::Condvar)>,
    release: Arc<(std::sync::Mutex<bool>, std::sync::Condvar)>,
}

impl GatewayConfigStore for PauseAfterPersistStore {
    fn public_urls(&self) -> ResolvedPublicUrls {
        ResolvedPublicUrls::default()
    }
    fn set_process_code_mode_enabled(&self, _enabled: bool) {}
    fn env_path(&self) -> PathBuf {
        self.path.with_file_name(".env")
    }
    fn persist(&self, cfg: &GatewayConfig) -> Result<(), labby_runtime::error::ToolError> {
        crate::gateway::config::write_gateway_config(&self.path, cfg)?;
        let (persisted_lock, persisted_cv) = &*self.persisted;
        *persisted_lock.lock().expect("persist signal lock") = true;
        persisted_cv.notify_all();
        let (release_lock, release_cv) = &*self.release;
        let mut released = release_lock.lock().expect("release lock");
        while !*released {
            released = release_cv.wait(released).expect("release wait");
        }
        Ok(())
    }
    fn persist_gateway_bearer_token<'a>(
        &'a self,
        _env_name: &'a str,
        _token_value: &'a str,
    ) -> StoreFuture<'a, Result<(), labby_runtime::error::ToolError>> {
        Box::pin(async { Ok(()) })
    }
    fn persist_service_env<'a>(
        &'a self,
        _service: &'a str,
        _values: &'a BTreeMap<String, String>,
    ) -> StoreFuture<'a, Result<(), labby_runtime::error::ToolError>> {
        Box::pin(async { Ok(()) })
    }
}

impl FaultAfterPersistStore {
    fn new(path: PathBuf) -> Self {
        Self {
            path,
            fail_next: std::sync::atomic::AtomicBool::new(false),
            process_code_mode_enabled: std::sync::atomic::AtomicBool::new(false),
        }
    }

    fn fail_next_reload(&self) {
        self.fail_next.store(true, Ordering::SeqCst);
    }

    fn process_code_mode_enabled(&self) -> bool {
        self.process_code_mode_enabled.load(Ordering::SeqCst)
    }
}

impl GatewayConfigStore for FaultAfterPersistStore {
    fn public_urls(&self) -> ResolvedPublicUrls {
        ResolvedPublicUrls::default()
    }

    fn set_process_code_mode_enabled(&self, enabled: bool) {
        self.process_code_mode_enabled
            .store(enabled, Ordering::SeqCst);
    }

    fn env_path(&self) -> PathBuf {
        self.path.with_file_name(".env")
    }

    fn persist(&self, cfg: &GatewayConfig) -> Result<(), labby_runtime::error::ToolError> {
        crate::gateway::config::write_gateway_config(&self.path, cfg)?;
        if self.fail_next.swap(false, Ordering::SeqCst) {
            std::fs::write(&self.path, "this is not valid toml = [").map_err(|error| {
                labby_runtime::error::ToolError::internal_message(error.to_string())
            })?;
        }
        Ok(())
    }

    fn persist_gateway_bearer_token<'a>(
        &'a self,
        _env_name: &'a str,
        _token_value: &'a str,
    ) -> StoreFuture<'a, Result<(), labby_runtime::error::ToolError>> {
        Box::pin(async { Ok(()) })
    }

    fn persist_service_env<'a>(
        &'a self,
        _service: &'a str,
        _values: &'a BTreeMap<String, String>,
    ) -> StoreFuture<'a, Result<(), labby_runtime::error::ToolError>> {
        Box::pin(async { Ok(()) })
    }
}

impl GatewayConfigStore for SlowPersistStore {
    fn public_urls(&self) -> ResolvedPublicUrls {
        ResolvedPublicUrls::default()
    }

    fn set_process_code_mode_enabled(&self, _enabled: bool) {}

    fn env_path(&self) -> PathBuf {
        PathBuf::from(".env")
    }

    fn persist(&self, _cfg: &GatewayConfig) -> Result<(), labby_runtime::error::ToolError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        std::thread::sleep(self.delay);
        Ok(())
    }

    fn persist_gateway_bearer_token<'a>(
        &'a self,
        _env_name: &'a str,
        _token_value: &'a str,
    ) -> StoreFuture<'a, Result<(), labby_runtime::error::ToolError>> {
        Box::pin(async { Ok(()) })
    }

    fn persist_service_env<'a>(
        &'a self,
        _service: &'a str,
        _values: &'a BTreeMap<String, String>,
    ) -> StoreFuture<'a, Result<(), labby_runtime::error::ToolError>> {
        Box::pin(async { Ok(()) })
    }
}

static DEPLOY_KNOWN_META: labby_primitives::plugin::PluginMeta =
    labby_primitives::plugin::PluginMeta {
        name: "deploy",
        display_name: "Deploy",
        description: "deploy (test stub)",
        category: labby_primitives::plugin::Category::Bootstrap,
        docs_url: "",
        required_env: &[],
        optional_env: &[],
        default_port: None,
        supports_multi_instance: false,
    };

static FIXTURE_REQUIRED_ENV: &[labby_primitives::plugin::EnvVar] = &[
    labby_primitives::plugin::EnvVar {
        name: "FIXTURE_URL",
        description: "Fixture service URL",
        example: "http://127.0.0.1:9999",
        secret: false,
        ui: None,
    },
    labby_primitives::plugin::EnvVar {
        name: "FIXTURE_TOKEN",
        description: "Fixture secret",
        example: "secret",
        secret: true,
        ui: None,
    },
];

static FIXTURE_SERVICE_META: labby_primitives::plugin::PluginMeta =
    labby_primitives::plugin::PluginMeta {
        name: "fixture-service",
        display_name: "Fixture Service",
        description: "test-only metadata-backed service",
        category: labby_primitives::plugin::Category::Bootstrap,
        docs_url: "",
        required_env: FIXTURE_REQUIRED_ENV,
        optional_env: &[],
        default_port: Some(9999),
        supports_multi_instance: false,
    };

impl crate::registry::InProcessServiceRegistry for DeployKnownRegistry {
    fn in_process_services(&self) -> Vec<Box<dyn crate::registry::InProcessService>> {
        Vec::new()
    }
}

impl crate::gateway::service_registry::GatewayServiceRegistry for DeployKnownRegistry {
    fn service_names(&self) -> Vec<&'static str> {
        vec!["deploy", "fixture-service"]
    }

    fn contains_service(&self, name: &str) -> bool {
        matches!(name, "deploy" | "fixture-service")
    }

    fn service_actions(
        &self,
        name: &str,
    ) -> Option<Vec<crate::gateway::service_registry::ServiceActionInfo>> {
        (name == "deploy").then(|| {
            vec![
                crate::gateway::service_registry::ServiceActionInfo {
                    name: "deploy.plan",
                    description: "Plan a deployment",
                    destructive: false,
                    requires_admin: false,
                },
                crate::gateway::service_registry::ServiceActionInfo {
                    name: "deploy.apply",
                    description: "Apply a deployment",
                    destructive: true,
                    requires_admin: true,
                },
            ]
        })
    }

    fn service_meta(&self, name: &str) -> Option<&'static labby_primitives::plugin::PluginMeta> {
        match name {
            "deploy" => Some(&DEPLOY_KNOWN_META),
            "fixture-service" => Some(&FIXTURE_SERVICE_META),
            _ => None,
        }
    }
}

/// Build an `Arc<dyn GatewayServiceRegistry>` that knows `deploy`.
fn deploy_known_registry() -> Arc<dyn crate::gateway::service_registry::GatewayServiceRegistry> {
    Arc::new(DeployKnownRegistry)
}

#[tokio::test(flavor = "current_thread")]
async fn persist_config_offloads_blocking_store_write() {
    let directory = tempfile::tempdir().expect("tempdir");
    let calls = Arc::new(AtomicUsize::new(0));
    let store = Arc::new(SlowPersistStore {
        calls: Arc::clone(&calls),
        delay: Duration::from_millis(150),
    });
    let manager = GatewayManager::with_store(
        directory.path().join("config.toml"),
        GatewayRuntimeHandle::default(),
        store,
    );
    let before = manager
        .published_runtime_loadout_snapshot("project")
        .await
        .generation();

    let persisting_manager = manager.clone();
    let persist_task = tokio::spawn(async move {
        persisting_manager
            .persist_config(GatewayConfig::default())
            .await
    });

    let timer_result = tokio::time::timeout(Duration::from_millis(50), async {
        tokio::time::sleep(Duration::from_millis(10)).await;
    })
    .await;

    assert!(
        timer_result.is_ok(),
        "blocking store persistence must not stall the async runtime"
    );
    persist_task.await.expect("persist task joins").unwrap();
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert_ne!(
        manager
            .published_runtime_loadout_snapshot("project")
            .await
            .generation(),
        before,
        "persisting runtime configuration must advance its publication generation"
    );
}

#[tokio::test]
async fn new_base_pool_carries_the_manager_usage_store() {
    let dir = tempfile::tempdir().unwrap();
    let usage_store = Arc::new(
        crate::usage::UsageStore::open(dir.path().join("usage.db"))
            .await
            .unwrap(),
    );
    let manager = GatewayManager::new(
        dir.path().join("config.toml"),
        GatewayRuntimeHandle::default(),
    )
    .with_usage_store(Arc::clone(&usage_store));

    let pool = manager.new_base_pool(Duration::from_secs(5), Duration::from_secs(5), false);

    assert!(
        pool.usage_store_is_wired(),
        "pools built by a manager with a usage store must inherit it"
    );
}

#[tokio::test]
async fn capability_use_lands_in_the_usage_store_with_caller_attribution() {
    let dir = tempfile::tempdir().unwrap();
    let usage_store = Arc::new(
        crate::usage::UsageStore::open(dir.path().join("usage.db"))
            .await
            .unwrap(),
    );
    let manager = GatewayManager::new(
        dir.path().join("config.toml"),
        GatewayRuntimeHandle::default(),
    )
    .with_usage_store(Arc::clone(&usage_store));
    let long_name = "x".repeat(2_000);
    labby_runtime::usage_actor::scope(Some("sub:fixture-actor".into()), async {
        manager.record_capability_use(super::CapabilityUse {
            capability: crate::usage::CAPABILITY_SNIPPETS,
            operation: "snippet.run",
            origin: crate::usage::LABBY_ORIGIN,
            name: "fixture-snippet",
            outcome: "ok",
            elapsed: Duration::from_millis(42),
            subject_scoped: false,
        });
        manager.record_capability_use(super::CapabilityUse {
            capability: crate::usage::CAPABILITY_SKILLS,
            operation: "skill.read",
            origin: "fixture-upstream",
            name: &long_name,
            outcome: "not_found",
            elapsed: Duration::from_millis(3),
            subject_scoped: true,
        });
    })
    .await;
    usage_store.drain_pending_writes().await;
    let (rows, _, _) = usage_store
        .list_calls(crate::usage::query::UsageCallsQuery {
            limit: 10,
            ..Default::default()
        })
        .await
        .unwrap();
    let scoped = rows
        .iter()
        .filter(|row| row.subject_scoped)
        .map(|row| row.capability.as_str())
        .collect::<Vec<_>>();
    assert_eq!(
        scoped,
        ["skills"],
        "subject scope is carried, not defaulted"
    );
    let mut rows = rows
        .into_iter()
        .map(|row| {
            (
                row.capability,
                row.operation,
                row.upstream,
                row.tool.len(),
                row.outcome,
                row.elapsed_ms,
                row.actor,
            )
        })
        .collect::<Vec<_>>();
    rows.sort();
    assert_eq!(
        rows,
        vec![
            (
                "skills".into(),
                "skill.read".into(),
                "fixture-upstream".into(),
                1_024,
                "not_found".into(),
                3,
                "sub:fixture-actor".into(),
            ),
            (
                "snippets".into(),
                "snippet.run".into(),
                "labby".into(),
                "fixture-snippet".len(),
                "ok".into(),
                42,
                "sub:fixture-actor".into(),
            ),
        ]
    );

    let metrics = manager
        .usage_metrics(crate::gateway::params::GatewayUsageMetricsParams {
            capability: Some("snippets".into()),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(
        metrics.total_calls, 1,
        "capability filter isolates snippet runs"
    );
}

#[tokio::test]
async fn code_mode_snippet_call_misses_are_counted_without_the_requested_name() {
    use labby_codemode::CodeModeHost as _;
    let dir = tempfile::tempdir().unwrap();
    let usage_store = Arc::new(
        crate::usage::UsageStore::open(dir.path().join("usage.db"))
            .await
            .unwrap(),
    );
    let manager = GatewayManager::new(
        dir.path().join("config.toml"),
        GatewayRuntimeHandle::default(),
    )
    .with_usage_store(Arc::clone(&usage_store));
    manager.record_snippet_call(None, "not_found", Duration::from_millis(2));
    manager.record_snippet_call(Some("fixture-snippet"), "ok", Duration::from_millis(3));
    usage_store.drain_pending_writes().await;
    let (rows, _, _) = usage_store
        .list_calls(crate::usage::query::UsageCallsQuery {
            limit: 10,
            ..Default::default()
        })
        .await
        .unwrap();
    let mut rows = rows
        .into_iter()
        .map(|row| {
            (
                row.capability,
                row.operation,
                row.upstream,
                row.tool,
                row.outcome,
            )
        })
        .collect::<Vec<_>>();
    rows.sort();
    assert_eq!(
        rows,
        vec![
            (
                "snippets".into(),
                "snippet.call".into(),
                "labby".into(),
                "(unresolved)".into(),
                "not_found".into(),
            ),
            (
                "snippets".into(),
                "snippet.call".into(),
                "labby".into(),
                "fixture-snippet".into(),
                "ok".into(),
            ),
        ]
    );
}

#[test]
fn capability_use_without_a_usage_store_is_a_no_op() {
    let dir = tempfile::tempdir().unwrap();
    let manager = GatewayManager::new(
        dir.path().join("config.toml"),
        GatewayRuntimeHandle::default(),
    );
    // No runtime is needed: the disabled store returns before spawning.
    manager.record_capability_use(super::CapabilityUse {
        capability: crate::usage::CAPABILITY_SKILLS,
        operation: "skill.get",
        origin: "labby",
        name: "fixture",
        outcome: "ok",
        elapsed: Duration::ZERO,
        subject_scoped: false,
    });
}

#[test]
fn new_base_pool_shares_header_recovery_metrics_across_generations() {
    let dir = tempfile::tempdir().unwrap();
    let manager = GatewayManager::new(
        dir.path().join("config.toml"),
        GatewayRuntimeHandle::default(),
    );
    let first = manager.new_base_pool(Duration::from_secs(5), Duration::from_secs(5), false);
    let second = manager.new_base_pool(Duration::from_secs(5), Duration::from_secs(5), false);

    assert_eq!(
        manager
            .header_recovery_metrics_store
            .record_mismatch_for_test("fixture"),
        1
    );
    assert_eq!(
        first.header_recovery_metrics("fixture").mismatch_detected,
        1
    );
    assert_eq!(
        second.header_recovery_metrics("fixture").mismatch_detected,
        1
    );
}

async fn dummy_auth_client() -> Arc<AuthClient<reqwest::Client>> {
    // See upstream/pool.rs::UpstreamPool::new for why this call is needed
    // under "rustls-no-provider" -- idempotent, safe to ignore Err.
    drop(rustls::crypto::ring::default_provider().install_default());
    let manager = AuthorizationManager::new("http://localhost")
        .await
        .expect("authorization manager");
    Arc::new(AuthClient::new(reqwest::Client::new(), manager))
}

async fn fixture_oauth_resources(dir: &tempfile::TempDir) -> (SqliteStore, EncryptionKey, String) {
    let sqlite = SqliteStore::open(dir.path().join("auth.sqlite"))
        .await
        .expect("sqlite store");
    let key_b64 = base64::engine::general_purpose::STANDARD.encode([7_u8; 32]);
    let key = load_key(&key_b64).expect("encryption key");
    (
        sqlite,
        key,
        "https://lab.example.com/v1/upstream-oauth/callback".to_string(),
    )
}

fn fixture_stdio_upstream(name: &str) -> UpstreamConfig {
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
        // This placeholder must exit promptly. Bare npx waits for input and
        // consumes the full handshake timeout on every config reload.
        command: Some("node".to_string()),
        args: vec!["--version".to_string()],
        env: BTreeMap::new(),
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

fn fixture_http_upstream(name: &str) -> UpstreamConfig {
    UpstreamConfig {
        secret_env: Default::default(),
        display_name: None,
        lifecycle: None,
        enabled: true,
        name: name.to_string(),
        url: Some("http://127.0.0.1:9/mcp".to_string()),
        transport: None,
        socket_path: None,
        headers: Default::default(),
        headers_env: Default::default(),
        agent_host_url: None,
        bearer_token_env: None,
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
        share_with_members: false,
        expose_skills: None,
        code_mode_hint: None,
        oauth: None,
        imported_from: None,
        priority: 1.0,
    }
}

fn fixture_import_source(server_name: &str) -> ImportSource {
    ImportSource::new(
        "codex",
        "/home/alice/.codex/config.toml",
        "2026-05-15T00:00:00Z",
    )
    .with_server_name(server_name)
}

fn fixture_discovered_http(name: &str) -> DiscoveredServer {
    let mut spec = fixture_http_upstream(name);
    spec.enabled = false;
    spec.imported_from = Some(fixture_import_source(name));
    DiscoveredServer {
        name: name.to_string(),
        spec,
        source_client: "codex".to_string(),
        source_path: "/home/alice/.codex/config.toml".to_string(),
        env_key_count: 0,
    }
}

fn fixture_oauth_upstream(name: &str, url: &str) -> UpstreamConfig {
    let mut upstream = fixture_http_upstream(name);
    upstream.url = Some(url.to_string());
    upstream.oauth = Some(UpstreamOauthConfig {
        mode: UpstreamOauthMode::AuthorizationCodePkce,
        registration: UpstreamOauthRegistration::Dynamic,
        scopes: None,
        credential: Default::default(),
        additional_endpoint_origins: vec![],
        prefer_client_metadata_document: None,
    });
    upstream
}

async fn code_mode_manager_with_pool(
    upstream: UpstreamConfig,
) -> (GatewayManager, Arc<UpstreamPool>) {
    code_mode_manager_with_upstreams(vec![upstream]).await
}

async fn code_mode_manager_with_upstreams(
    upstream: Vec<UpstreamConfig>,
) -> (GatewayManager, Arc<UpstreamPool>) {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("config.toml");
    let runtime = GatewayRuntimeHandle::default();
    let pool = Arc::new(UpstreamPool::new());
    runtime.swap(Some(Arc::clone(&pool))).await;
    let mut manager = GatewayManager::new(path, runtime);
    // `GatewayManager::new` pins the Code Mode catalog cache next to `path`.
    // Keep the scratch directory alive so cold-connect refreshes land there
    // instead of recreating a removed directory or touching the Labby home.
    manager.retain_scratch_dir_for_tests(dir);
    manager
        .seed_config_unchecked_for_tests(GatewayConfig {
            code_mode: CodeModeConfig {
                enabled: true,
                ..CodeModeConfig::default()
            },
            upstream,
            ..GatewayConfig::default()
        })
        .await;
    (manager, pool)
}

fn healthy_entry_with_tool(upstream: &str, tool_name: &str) -> UpstreamEntry {
    let upstream_name: Arc<str> = Arc::from(upstream);
    let schema = Arc::new(serde_json::Map::new());
    let tool = rmcp::model::Tool::new(
        tool_name.to_string(),
        format!("{tool_name} description"),
        schema,
    );
    let upstream_tool = UpstreamTool {
        tool,
        input_schema: None,
        output_schema: None,
        upstream_name: Arc::clone(&upstream_name),
        destructive: false,
    };
    fixture_upstream_entry(
        upstream,
        HashMap::from([(tool_name.to_string(), upstream_tool)]),
    )
}

fn healthy_entry_with_typed_tool(
    upstream: &str,
    tool_name: &str,
    output_schema: serde_json::Value,
) -> UpstreamEntry {
    let upstream_name: Arc<str> = Arc::from(upstream);
    let schema = Arc::new(serde_json::Map::new());
    let tool = rmcp::model::Tool::new(
        tool_name.to_string(),
        format!("{tool_name} description"),
        schema,
    );
    let upstream_tool = UpstreamTool {
        tool,
        input_schema: None,
        output_schema: Some(output_schema.into()),
        upstream_name: Arc::clone(&upstream_name),
        destructive: false,
    };
    fixture_upstream_entry(
        upstream,
        HashMap::from([(tool_name.to_string(), upstream_tool)]),
    )
}

fn fixture_upstream_entry(upstream: &str, tools: HashMap<String, UpstreamTool>) -> UpstreamEntry {
    UpstreamEntry {
        name: Arc::from(upstream),
        tools,
        exposure_policy: ToolExposurePolicy::All,
        resource_exposure_policy: ToolExposurePolicy::All,
        prompt_exposure_policy: ToolExposurePolicy::All,
        skill_exposure_policy: SkillExposurePolicy::all(),
        proxy_skills: false,
        proxy_apps: false,
        supports_skills: None,
        extensions: None,
        proxy_resources: true,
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

fn fixture_protected_route(name: &str) -> ProtectedMcpRouteConfig {
    ProtectedMcpRouteConfig {
        name: name.to_string(),
        enabled: true,
        public_host: "mcp.example.com".to_string(),
        public_path: "/syslog".to_string(),
        upstream: None,
        backend_url: "http://100.64.0.10:3100".to_string(),
        backend_mcp_path: "/mcp".to_string(),
        scopes: vec!["mcp:read".to_string(), "mcp:write".to_string()],
        health_path: Some("/health".to_string()),
        target: None,
    }
}

mod scoped_observation;

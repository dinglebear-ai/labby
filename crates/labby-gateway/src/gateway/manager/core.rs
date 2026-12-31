//! Construction surface for [`GatewayManager`]: `new()`, the `with_*` builder
//! chain, the `from_config` factory, and small accessors.

use std::path::PathBuf;
use std::sync::Arc;
#[cfg(test)]
use std::sync::atomic::AtomicU8;
use std::sync::atomic::AtomicU64;

use arc_swap::ArcSwap;
use tokio::sync::{Mutex, RwLock};

use labby_auth::upstream::cache::OauthClientCache;
use labby_auth::upstream::encryption::EncryptionKey;
use labby_auth::upstream::manager::UpstreamOauthManager;
use labby_runtime::CodeModeAppState;
use labby_runtime::error::ToolError;
use labby_runtime::gateway_config::GatewayConfig;
use rmcp::model::{
    CallToolRequestParams, CallToolResponse, ErrorData, GetPromptRequestParams, GetPromptResult,
    ReadResourceRequestParams, ReadResourceResult,
};

use crate::gateway::code_mode::{CodeModeHistory, CodeModeSourceStore};
use crate::gateway::config::{normalize_config, validate_config};
#[cfg(any(test, feature = "testkit"))]
use crate::gateway::config_store::FsGatewayConfigStore;
use crate::gateway::config_store::GatewayConfigStore;
use crate::gateway::protected_routes::ProtectedRouteIndex;
use crate::gateway::service_registry::{
    EmptyServiceRegistry, GatewayServiceRegistry, PublishedServiceRegistrySnapshot,
    PublishedServiceRegistryState, ServiceRegistryPublicationError,
};
use crate::gateway::types::CatalogChangeNotifier;
use crate::upstream::pool::{
    ExactPromptCallError, ExactResourceReadError, ExactToolCallError, HeaderRecoveryMetricsStore,
    InProcessConnector, PromptCatalogGeneration, ResourceCatalogGeneration, ToolCatalogGeneration,
    UpstreamPool,
};

use super::{
    GatewayManager, GatewayRuntimeConfigGeneration, GatewayRuntimeHandle, PoolPublicationGeneration,
};

/// An exact startup publication whose recovery has not yet been armed.
#[must_use]
pub struct SeededStartupRecovery {
    config: GatewayRuntimeConfigGeneration,
    pool: PoolPublicationGeneration,
}

/// Redacted outcome of exact Prompt publication freshness validation/execution.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum PublishedPromptCallError {
    #[error("published prompt target is unavailable")]
    Unavailable,
    #[error("published prompt call queue is unavailable")]
    QueueUnavailable,
    #[error("published prompt call failed")]
    Upstream,
    #[error("published prompt call timed out")]
    Timeout,
    #[error("published prompt call was cancelled")]
    Cancelled,
}

/// Redacted outcome of exact Resource publication freshness validation/read.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum PublishedResourceReadError {
    #[error("published resource target is unavailable")]
    Unavailable,
    #[error("published resource read queue is unavailable")]
    QueueUnavailable,
    #[error("published resource read failed")]
    Upstream,
    #[error("published resource read timed out")]
    Timeout,
    #[error("published resource read was cancelled")]
    Cancelled,
    #[error("published resource response is too large")]
    TooLarge,
}

#[derive(Debug, thiserror::Error)]
pub enum PublishedToolCallError {
    #[error("published tool target is unavailable")]
    Unavailable,
    #[error("tool publication changed after dispatch")]
    AuthorityChanged,
    #[error("published tool call queue is unavailable")]
    QueueUnavailable,
    #[error("upstream tool returned an MCP error")]
    Mcp(ErrorData),
    #[error("upstream tool transport failed")]
    Transport,
    #[error("upstream tool protocol failed")]
    Protocol,
    #[error("published tool call timed out")]
    Timeout,
    #[error("published tool call was cancelled")]
    Cancelled,
    #[error("upstream tool input-required rounds were exceeded")]
    InputRequiredRoundsExceeded,
    #[error("published tool call failed")]
    Other,
    #[error("published tool response is too large")]
    TooLarge,
}

// ── Gateway manager factory (A-H3) ────────────────────────────────────────────

/// All inputs needed to assemble a `GatewayManager` without repeating the
/// `new().with_*()...seed_config()` builder chain at every call site.
///
/// Used by `GatewayManager::from_config`.  Callers that need MCP peer
/// notifications should call `manager.set_notifier(...)` right after
/// `from_config`, before the first `seed_config` call.
pub struct GatewayManagerConfig {
    /// Path to the `config.toml` the manager owns.
    pub config_path: PathBuf,
    /// Host-owned persistence + environment seam.
    pub store: Arc<dyn GatewayConfigStore>,
    /// Pre-built builtin-service registry (host-injected).
    pub registry: Arc<dyn GatewayServiceRegistry>,
    /// Optional in-process MCP connector.  Required on the `serve` path;
    /// optional for one-shot CLI commands that don't need in-process peers.
    pub in_process_connector: Option<InProcessConnector>,
    /// Optional upstream OAuth runtime.  `None` when OAuth is not configured.
    pub oauth: Option<GatewayOauthConfig>,
    pub resource_registry: Option<labby_auth::resource_registry::ResourceRegistry>,
    /// Optional call-usage recorder, shared with every `UpstreamPool` the
    /// manager builds. `None` disables telemetry capture.
    pub usage_store: Option<Arc<crate::usage::UsageStore>>,
    /// Durable public-to-native MCP task route metadata store.
    pub task_route_store: Option<Arc<crate::upstream::pool::TaskRouteStore>>,
    /// Shared live state for the explicit Code Mode MCP App surface.
    pub code_mode_app_state: CodeModeAppState,
    pub execution_capability_provider:
        Option<Arc<dyn crate::gateway::execution_loadout::ExecutionCapabilityCatalogProvider>>,
}

/// OAuth components needed by the manager, bundled to avoid partial-move issues.
pub struct GatewayOauthConfig {
    pub managers: Arc<dashmap::DashMap<String, UpstreamOauthManager>>,
    pub cache: OauthClientCache,
    pub sqlite: labby_auth::sqlite::SqliteStore,
    pub key: EncryptionKey,
    pub redirect_uri: String,
}

impl GatewayManager {
    /// Attach process-owned rolling admission before publishing the manager.
    /// Installing these trackers does not prove preexisting work has settled.
    /// Only a uniquely owned, unpublished, never-started Code Mode pool may
    /// account from a known predecessor. Any real unqualified execution
    /// withdraws that baseline. Upstream async work requires separate proof.
    #[must_use]
    pub fn with_rolling_drain_sources(
        mut self,
        code_mode: Arc<dyn labby_runtime::RuntimeDrainSource>,
        upstream: Arc<dyn labby_runtime::RuntimeDrainSource>,
    ) -> Self {
        if let Some(pool) = Arc::get_mut(&mut self.code_mode_runner_pool) {
            pool.attach_rolling_source_and_qualify_unused(code_mode);
        } else {
            code_mode.mark_unknown();
        }
        self.rolling_upstream_source = Some(upstream);
        self
    }

    /// Assemble a `GatewayManager` from a `GatewayManagerConfig` (A-H3).
    ///
    /// Collapses the duplicated builder chains in `cli/gateway.rs`,
    /// `cli/serve.rs`, and test harnesses into one call site.
    pub fn from_config(
        cfg: GatewayManagerConfig,
        runtime: GatewayRuntimeHandle,
    ) -> Result<Self, ToolError> {
        let mut manager = Self::try_with_store(cfg.config_path, runtime, cfg.store)?
            .with_builtin_service_registry(cfg.registry);
        manager.code_mode_app_state = cfg.code_mode_app_state;

        if let Some(connector) = cfg.in_process_connector {
            manager = manager.with_in_process_connector(connector);
        }
        if let Some(oauth) = cfg.oauth {
            manager = manager
                .with_upstream_oauth_managers(oauth.managers)
                .with_oauth_client_cache(oauth.cache)
                .with_oauth_resources(oauth.sqlite, oauth.key, oauth.redirect_uri);
        }
        if let Some(registry) = cfg.resource_registry {
            manager = manager.with_resource_registry(registry);
        }
        if let Some(store) = cfg.usage_store {
            manager = manager.with_usage_store(store);
        }
        if let Some(store) = cfg.task_route_store {
            manager = manager.with_task_route_store(store);
        }
        manager.execution_capability_provider = cfg.execution_capability_provider;
        Ok(manager)
    }
}

impl GatewayManager {
    /// Construct a manager with the testkit filesystem-backed config store.
    ///
    /// In this crate's own test builds the one-shot Code Mode catalog cache is
    /// pinned next to `path`, so a manager built for a test never reads or
    /// writes the Labby home of whoever runs the suite. The override field is
    /// `cfg(test)`, so `testkit` consumers keep the product location.
    /// Production callers use [`Self::from_config`] or [`Self::with_store`] so
    /// the host owns config rendering and credential persistence.
    #[cfg(any(test, feature = "testkit"))]
    pub fn new(path: PathBuf, runtime: GatewayRuntimeHandle) -> Self {
        let store = Arc::new(FsGatewayConfigStore::new(path.clone()));
        #[cfg(test)]
        let catalog_cache_path = path.with_file_name("codemode-catalog.json");
        #[cfg_attr(not(test), allow(unused_mut))]
        let mut manager = Self::with_store(path, runtime, store);
        #[cfg(test)]
        {
            manager.code_mode_catalog_cache_path = Some(catalog_cache_path);
        }
        manager
    }

    /// Keep `dir` alive for as long as any clone of this manager exists.
    ///
    /// Fixture helpers build a manager inside a temporary directory and return
    /// only the manager. Without this guard the directory is removed when the
    /// helper returns, and the first catalog cache write would recreate it as
    /// an orphan under the system temporary directory.
    #[cfg(test)]
    pub(crate) fn retain_scratch_dir_for_tests(&mut self, dir: tempfile::TempDir) {
        self._test_scratch_dir = Some(Arc::new(dir));
    }

    /// Construct a manager with an explicit host-owned config store.
    pub fn with_store(
        path: PathBuf,
        runtime: GatewayRuntimeHandle,
        store: Arc<dyn GatewayConfigStore>,
    ) -> Self {
        Self::try_with_store(path, runtime, store)
            .expect("current executable must resolve for Code Mode runner pool")
    }

    /// Construct a manager with an explicit host-owned config store, surfacing
    /// runner bootstrap failures for production constructors.
    pub fn try_with_store(
        path: PathBuf,
        runtime: GatewayRuntimeHandle,
        store: Arc<dyn GatewayConfigStore>,
    ) -> Result<Self, ToolError> {
        let registry: Arc<dyn GatewayServiceRegistry> = Arc::new(EmptyServiceRegistry);
        let execution_loadouts =
            super::super::execution_loadout::ExecutionLoadoutStore::load(&path)
                .map_err(ToolError::from)?;
        #[cfg(not(any(test, feature = "testkit")))]
        let agent_executions = super::super::agent_execution::AgentExecutionStore::open(
            path.with_file_name("agent-executions.sqlite3"),
        )?;
        #[cfg(any(test, feature = "testkit"))]
        let agent_executions =
            super::super::agent_execution::AgentExecutionStore::open_in_memory()?;
        let catalog_cache_capacity = std::num::NonZeroUsize::new(8).unwrap();
        Ok(Self {
            path,
            store,
            runtime,
            config: Arc::new(RwLock::new(GatewayConfig::default())),
            publication_barrier: Arc::new(RwLock::new(())),
            runtime_config_generation: Arc::new(AtomicU64::new(
                super::publication::next_runtime_config_generation(),
            )),
            config_mutation: Arc::new(Mutex::new(())),
            restarts_in_flight: Arc::new(std::sync::Mutex::new(std::collections::HashSet::new())),
            runtime_process_status_cache: Arc::new(Default::default()),
            mcp_catalog_refresh_inflight: Arc::new(Mutex::new(std::collections::HashSet::new())),
            mcp_catalog_refresh_failures: Arc::new(Mutex::new(std::collections::HashSet::new())),
            execution_loadouts: Arc::new(RwLock::new(execution_loadouts)),
            #[cfg(test)]
            execution_loadout_fail_persist: Arc::new(AtomicU8::new(0)),
            #[cfg(test)]
            execution_loadout_activation_hook: Arc::new(std::sync::Mutex::new(None)),
            execution_capabilities: Arc::new(ArcSwap::from_pointee(
                super::super::execution_loadout::PublishedCapabilityCatalog::default(),
            )),
            execution_capability_publication: Arc::new(std::sync::RwLock::new(())),
            execution_capability_provider: None,
            code_mode_skill_provider: None,
            code_mode_artifact_search_provider: None,
            code_mode_personal_oauth_provider: None,
            code_mode_native_provider: None,
            personal_oauth_return_origins: Arc::new(Vec::new()),
            agent_executions: Arc::new(agent_executions),
            agent_execution_cancellations: Arc::new(dashmap::DashMap::new()),
            code_mode_app_state: CodeModeAppState::default(),
            lazy_pool_init: Arc::new(Mutex::new(())),
            code_mode_example_memo: Default::default(),
            notifier: None,
            oauth_client_cache: None,
            upstream_oauth_managers: None,
            oauth_status_discovery_cache: Arc::new(Mutex::new(std::collections::HashMap::new())),
            oauth_status_discovery_locks: Arc::new(dashmap::DashMap::new()),
            builtin_service_registry: Arc::new(ArcSwap::from_pointee(
                PublishedServiceRegistryState::new(registry),
            )),
            builtin_service_registry_publication: Arc::new(std::sync::Mutex::new(())),
            oauth_sqlite: None,
            oauth_key: None,
            oauth_redirect_uri: None,
            resource_registry: None,
            usage_store: None,
            task_route_store: None,
            header_recovery_metrics_store: HeaderRecoveryMetricsStore::default(),
            step_journal: None,
            step_buffers: Arc::new(std::sync::Mutex::new(std::collections::HashMap::new())),
            protected_route_index: Arc::new(RwLock::new(ProtectedRouteIndex::default())),
            code_mode_history: Arc::new(Mutex::new(CodeModeHistory::default())),
            code_mode_source_store: Arc::new(Mutex::new(CodeModeSourceStore::default())),
            in_process_connector: None,
            code_mode_refresh_flights: Arc::new(Mutex::new(std::collections::HashMap::new())),
            code_mode_upstream_checks: Arc::default(),
            code_mode_cache_sync_after: Arc::new(Mutex::new(None)),
            rolling_upstream_source: None,
            code_mode_warm_up_active: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            #[cfg(test)]
            code_mode_warm_up_task_spawns: Arc::new(AtomicU64::new(0)),
            code_mode_catalog_render_cache: Arc::new(Mutex::new(lru::LruCache::new(
                catalog_cache_capacity,
            ))),
            code_mode_catalog_render_flights: Arc::new(
                Mutex::new(std::collections::HashMap::new()),
            ),
            #[cfg(test)]
            code_mode_catalog_cache_path: None,
            #[cfg(test)]
            _test_scratch_dir: None,
            code_mode_embedding_cache: Arc::new(Mutex::new(lru::LruCache::new(
                catalog_cache_capacity,
            ))),
            code_mode_embedding_flights: Arc::new(Mutex::new(std::collections::HashMap::new())),
            semantic_search_last_failure: Arc::new(RwLock::new(None)),
            code_mode_snippet_metadata_cache: Arc::new(Mutex::new(None)),
            code_mode_runner_pool: Arc::new(crate::gateway::code_mode::RunnerPool::from_env()?),
            openapi_registry: labby_openapi::OpenApiRegistry::default(),
            openapi_http_client: labby_openapi::http::build_dispatch_client()?,
            core_provider_client: None,
            client_registry: labby_runtime::client_registry::ClientRegistryHandle::default(),
        })
    }

    /// Inject the Code Mode `openapi` provider registry + hardened dispatch
    /// client, built at `labby serve` startup. Without this the registry is empty
    /// (no `openapi` specs) and the shim is never emitted.
    #[must_use]
    pub fn with_openapi(
        mut self,
        registry: labby_openapi::OpenApiRegistry,
        client: reqwest::Client,
    ) -> Self {
        self.openapi_registry = registry;
        self.openapi_http_client = client;
        self
    }

    /// Attach the private Core provider used to augment Labby's existing Code
    /// Mode host. This does not register another MCP upstream or tool surface.
    #[must_use]
    pub fn with_core_provider_client(
        mut self,
        client: crate::core_provider::CoreProviderClient,
    ) -> Self {
        self.core_provider_client = Some(client);
        self
    }

    /// Probe the configured Core provider without requiring actor authority.
    pub async fn core_provider_health(
        &self,
    ) -> Result<(), crate::core_provider::CoreProviderError> {
        let provider = self
            .core_provider_client
            .as_ref()
            .ok_or(crate::core_provider::CoreProviderError::Configuration)?;
        provider.health().await
    }

    /// Attach the product-host provider for canonical Agent Skills used by
    /// Code Mode discovery and explicit Skill reads.
    #[must_use]
    pub fn with_code_mode_skill_provider(
        mut self,
        provider: Arc<dyn crate::gateway::code_mode::skills::CodeModeSkillProvider>,
    ) -> Self {
        self.code_mode_skill_provider = Some(provider);
        self
    }

    /// Attach the product-host provider for query-driven artifact discovery.
    #[must_use]
    pub fn with_code_mode_artifact_search_provider(
        mut self,
        provider: Arc<dyn crate::gateway::code_mode::skills::CodeModeArtifactSearchProvider>,
    ) -> Self {
        self.code_mode_artifact_search_provider = Some(provider);
        self
    }

    /// Attach the product authority adapter for personal OAuth Code Mode calls.
    #[must_use]
    pub fn with_code_mode_personal_oauth_provider(
        mut self,
        provider: Arc<dyn crate::gateway::code_mode::oauth::CodeModePersonalOauthProvider>,
    ) -> Self {
        self.code_mode_personal_oauth_provider = Some(provider);
        self
    }

    /// Attach the product adapter that serves Labby's own services to Code
    /// Mode under the `labby` namespace with each request's own authority.
    #[must_use]
    pub fn with_code_mode_native_provider(
        mut self,
        provider: Arc<dyn crate::gateway::code_mode::native::CodeModeNativeProvider>,
    ) -> Self {
        self.code_mode_native_provider = Some(provider);
        self
    }

    /// Allow personal upstream OAuth to return the browser to these exact
    /// https origins (`[auth] personal_oauth_return_origins`).
    #[must_use]
    pub fn with_personal_oauth_return_origins(mut self, origins: Vec<String>) -> Self {
        self.personal_oauth_return_origins = Arc::new(origins);
        self
    }

    /// Whether `candidate` is an allowed personal OAuth return destination.
    pub fn personal_oauth_return_allowed(&self, candidate: &str) -> bool {
        labby_auth::config::personal_oauth_return_allowed(
            &self.personal_oauth_return_origins,
            candidate,
        )
    }

    pub(crate) fn has_code_mode_personal_oauth_provider(&self) -> bool {
        self.code_mode_personal_oauth_provider.is_some()
    }

    /// Override the subprocess used for Code Mode runner execution.
    ///
    /// The Labby binary uses the default self-reexec seam. Embedders and test
    /// harnesses whose current executable is not the Labby binary can provide
    /// the equivalent program and arguments explicitly.
    #[must_use]
    pub fn with_code_mode_runner_spawn(
        mut self,
        spawn: crate::gateway::code_mode::RunnerSpawn,
    ) -> Self {
        self.code_mode_runner_pool =
            Arc::new(crate::gateway::code_mode::RunnerPool::with_spawn(spawn));
        self
    }

    /// Attach a call-usage recorder, shared with every `UpstreamPool` this
    /// manager builds via `new_base_pool`.
    #[must_use]
    pub fn with_usage_store(mut self, store: Arc<crate::usage::UsageStore>) -> Self {
        self.usage_store = Some(store);
        self
    }

    #[must_use]
    pub fn with_task_route_store(
        mut self,
        store: Arc<crate::upstream::pool::TaskRouteStore>,
    ) -> Self {
        self.task_route_store = Some(store);
        self
    }

    /// Attach the durable `codemode.step` journal store. Without this,
    /// `record_step` is a pure no-op (write-free) and no run is journaled.
    #[must_use]
    pub fn with_step_journal(
        mut self,
        store: Arc<crate::codemode_journal::StepJournalStore>,
    ) -> Self {
        self.step_journal = Some(store);
        self
    }

    /// Inject the live inbound MCP client/session registry, built at `labby
    /// serve` startup by cloning the same handle the MCP transport layer
    /// (`LabMcpServer`/`PeerNotifier`) writes to. Without this,
    /// `gateway.clients.list` always returns an empty list.
    #[must_use]
    pub fn with_client_registry(
        mut self,
        client_registry: labby_runtime::client_registry::ClientRegistryHandle,
    ) -> Self {
        self.client_registry = client_registry;
        self
    }

    /// Override the `.env` path used by config persistence helpers (test only).
    ///
    /// Rebuilds the default filesystem store so writes land beside the temp
    /// `config.toml` instead of `~/.labby/.env`.
    #[cfg(any(test, feature = "testkit"))]
    #[must_use]
    pub fn with_env_path(mut self, path: PathBuf) -> Self {
        self.store = Arc::new(FsGatewayConfigStore::new(self.path.clone()).with_env_path(path));
        self
    }

    /// Attach a connector for in-process (built-in) service peers.
    ///
    /// The connector is propagated to every `UpstreamPool` the manager creates
    /// so built-in lab services are accessible as in-process MCP peers.
    #[must_use]
    pub fn with_in_process_connector(mut self, connector: InProcessConnector) -> Self {
        self.in_process_connector = Some(connector);
        self
    }

    #[must_use]
    pub fn with_builtin_service_registry(
        mut self,
        registry: Arc<dyn GatewayServiceRegistry>,
    ) -> Self {
        self.builtin_service_registry = Arc::new(ArcSwap::from_pointee(
            PublishedServiceRegistryState::new(registry),
        ));
        self.builtin_service_registry_publication = Arc::new(std::sync::Mutex::new(()));
        self
    }

    /// Atomically replace the registry and its materialized service catalog.
    ///
    /// This does not notify catalog watchers or rebuild the published upstream
    /// pool, so it makes no immediate in-process peer routability guarantee.
    pub fn set_builtin_service_registry(&self, registry: Arc<dyn GatewayServiceRegistry>) {
        let _publication = self
            .builtin_service_registry_publication
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        self.builtin_service_registry
            .store(Arc::new(PublishedServiceRegistryState::new(registry)));
    }

    pub(crate) fn builtin_service_registry(&self) -> Arc<dyn GatewayServiceRegistry> {
        self.builtin_service_registry.load().registry()
    }

    /// Observe the exact immutable built-in service/action catalog materialized
    /// when the current registry was published.
    pub fn published_service_registry_snapshot(
        &self,
    ) -> Result<PublishedServiceRegistrySnapshot, ServiceRegistryPublicationError> {
        self.builtin_service_registry.load().snapshot()
    }

    pub(super) fn registered_service_meta(
        &self,
        service: &str,
    ) -> Option<&'static labby_primitives::plugin::PluginMeta> {
        self.builtin_service_registry().service_meta(service)
    }

    #[must_use]
    pub fn with_oauth_resources(
        mut self,
        sqlite: labby_auth::sqlite::SqliteStore,
        key: EncryptionKey,
        redirect_uri: String,
    ) -> Self {
        self.oauth_sqlite = Some(sqlite);
        self.oauth_key = Some(key);
        self.oauth_redirect_uri = Some(Arc::new(redirect_uri));
        self
    }

    #[must_use]
    pub fn with_oauth_client_cache(mut self, cache: OauthClientCache) -> Self {
        self.oauth_client_cache = Some(cache);
        self
    }

    #[must_use]
    pub fn with_resource_registry(
        mut self,
        registry: labby_auth::resource_registry::ResourceRegistry,
    ) -> Self {
        self.resource_registry = Some(registry);
        self
    }

    #[must_use]
    pub fn resource_registry(&self) -> Option<labby_auth::resource_registry::ResourceRegistry> {
        self.resource_registry.clone()
    }

    #[must_use]
    pub fn with_upstream_oauth_managers(
        mut self,
        managers: Arc<dashmap::DashMap<String, UpstreamOauthManager>>,
    ) -> Self {
        self.upstream_oauth_managers = Some(managers);
        self
    }

    /// Attach a catalog-change notifier (e.g. the MCP peer notifier).
    ///
    /// Must be called before any operations that trigger catalog changes
    /// (add, update, remove, reload) if the caller wants notifications.
    pub fn set_notifier(&mut self, notifier: CatalogChangeNotifier) {
        self.notifier = Some(notifier);
    }

    #[must_use]
    pub fn code_mode_app_state(&self) -> CodeModeAppState {
        self.code_mode_app_state.clone()
    }

    /// Publish the real configuration while keeping startup recovery disabled.
    /// The caller must consume the returned generation token only after its
    /// installation admission opens. This does not certify upstream health.
    pub async fn try_seed_config_deferred(
        &self,
        mut config: GatewayConfig,
    ) -> Result<SeededStartupRecovery, ToolError> {
        normalize_config(&mut config)?;
        validate_config(&config)?;
        let _publication = self.publication_barrier.write().await;
        let snapshot = self.runtime.published_pool_snapshot();
        let generation = snapshot.generation();
        let pool = snapshot.into_pool().ok_or_else(|| ToolError::Conflict {
            message: "startup preparation requires a published pool".into(),
            existing_id: "gateway_pool".into(),
        })?;
        self.runtime
            .apply_to_exact_pool_publication(generation, &pool, || async {
                if !pool.startup_recovery_is_unarmed().await {
                    return Err(ToolError::Conflict {
                        message: "startup preparation requires an unarmed recovery pool".into(),
                        existing_id: "gateway_pool".into(),
                    });
                }
                self.publish_seed_config(config).await;
                Ok(SeededStartupRecovery {
                    config: self.current_runtime_config_generation(),
                    pool: generation,
                })
            })
            .await
            .ok_or_else(|| ToolError::Conflict {
                message: "startup pool publication changed during preparation".into(),
                existing_id: "gateway_pool".into(),
            })?
    }

    /// Arm recovery for the exact prepared generation, never one replaced by a
    /// newer config/pool. Consumption is not proof of remote settlement.
    pub async fn start_seeded_recovery(&self, prepared: SeededStartupRecovery) -> bool {
        let _publication = self.publication_barrier.write().await;
        if self.current_runtime_config_generation() != prepared.config {
            return false;
        }
        let snapshot = self.runtime.published_pool_snapshot();
        let Some(pool) = snapshot.into_pool() else {
            return false;
        };
        self.runtime
            .apply_to_exact_pool_publication(prepared.pool, &pool, || async {
                self.arm_recovery_for_pool(&pool).await;
            })
            .await
            .is_some()
    }

    pub async fn try_seed_config(&self, mut config: GatewayConfig) -> Result<(), ToolError> {
        // config.rs normalizes legacy code_mode before calling seed_config;
        // do not re-normalize here with false — that would incorrectly promote
        // legacy upstream config when the root [code_mode] is explicitly disabled.
        normalize_config(&mut config)?;
        validate_config(&config)?;
        self.seed_config_unchecked(config).await
    }

    pub async fn seed_config(&self, mut config: GatewayConfig) {
        normalize_config(&mut config).expect("gateway seed config should normalize");
        validate_config(&config).expect("gateway seed config should validate");
        if let Err(error) = self.seed_config_unchecked(config).await {
            tracing::warn!(%error, "gateway seed skipped after publication closure");
        }
    }

    #[doc(hidden)]
    pub async fn seed_config_unchecked_for_tests(&self, config: GatewayConfig) {
        self.seed_config_unchecked(config)
            .await
            .expect("test gateway seed");
    }

    async fn seed_config_unchecked(&self, config: GatewayConfig) -> Result<(), ToolError> {
        let _publication = self.publication_barrier.write().await;
        if self.runtime.publication_closed() {
            return Err(ToolError::internal_message(
                "upstream pool publication is closed",
            ));
        }
        self.publish_seed_config(config).await;
        self.arm_seeded_recovery().await;
        Ok(())
    }

    async fn publish_seed_config(&self, config: GatewayConfig) {
        self.store
            .set_process_code_mode_enabled(config.code_mode.enabled);
        self.code_mode_app_state
            .set_enabled(config.code_mode.mcp_ui_enabled);
        *self.protected_route_index.write().await =
            ProtectedRouteIndex::from_routes(&config.protected_mcp_routes);
        self.publish_runtime_config(config).await;
    }

    async fn arm_seeded_recovery(&self) {
        // Startup may already have published a lazy pool before committing its
        // configuration. Apply recovery only to that published pool after the
        // config commit; no private candidate or suppressed runtime is armed.
        if let Some(pool) = self.runtime.current_pool().await {
            self.arm_recovery_for_pool(&pool).await;
        }
        // No synchronous cold-connect happens here. Explicit first use can
        // connect immediately; opt-in background recovery waits for its interval.
    }

    async fn arm_recovery_for_pool(&self, pool: &UpstreamPool) {
        let config = self.config.read().await;
        pool.set_auto_reconnect(config.gateway.auto_reconnect);
        pool.ensure_recovery_tasks(&config.upstream).await;
    }

    /// Identity of the currently published pool; an observation, never an authorization grant.
    pub fn current_pool_publication_generation(&self) -> PoolPublicationGeneration {
        self.runtime.published_pool_snapshot().generation()
    }

    pub fn current_pool_sync(&self) -> Option<Arc<UpstreamPool>> {
        self.runtime.current_pool_sync()
    }

    pub async fn current_pool(&self) -> Option<Arc<UpstreamPool>> {
        self.runtime.current_pool().await
    }

    /// Stop every upstream of a process that is about to end, in bounded time.
    pub async fn shutdown_upstream_pool(&self) {
        // Selective reconcile can rearm the current pool without a swap.
        // Give the actual manager mutation and lazy-publication owners a
        // bounded opportunity to finish before closing their shared runtime.
        let manager_owner = tokio::time::timeout(std::time::Duration::from_secs(1), async {
            let mutation = self.config_mutation.lock().await;
            let publication = self.publication_barrier.write().await;
            self.runtime.request_publication_close();
            drop(publication);
            mutation
        })
        .await;
        if manager_owner.is_err() {
            self.runtime.withdraw_local_closure();
            self.runtime.request_publication_close();
        }
        if !self
            .runtime
            .close_and_drain_local(std::time::Duration::from_secs(10))
            .await
        {
            if let Some(source) = &self.rolling_upstream_source {
                source.mark_unknown();
            }
            tracing::warn!("local upstream pool closure unconfirmed");
        }
        drop(manager_owner);
    }

    /// Execute a caller-selected exact Prompt target only while the manager
    /// still publishes the caller's expected pool revision.
    ///
    /// Pool and Prompt generations are observations, not capabilities. This
    /// method validates publication/catalog/connection freshness but performs
    /// no Project, route, Loadout, identity, or permission authorization.
    /// Callers must separately derive the target from a trusted, current
    /// `AssetUse` decision. The live MCP handler does not call this unmounted
    /// prerequisite yet.
    pub async fn execute_published_prompt_exact(
        &self,
        pool_generation: PoolPublicationGeneration,
        prompt_generation: PromptCatalogGeneration,
        upstream_name: &str,
        native_name: &str,
        params: GetPromptRequestParams,
    ) -> Result<GetPromptResult, PublishedPromptCallError> {
        let first = self.runtime.published_pool_snapshot();
        if first.generation() != pool_generation {
            return Err(PublishedPromptCallError::Unavailable);
        }
        let Some(pool) = first.into_pool() else {
            return Err(PublishedPromptCallError::Unavailable);
        };
        let prepared = pool
            .prepare_published_prompt_exact(upstream_name, native_name, prompt_generation, params)
            .await;
        let applying_pool = Arc::clone(&pool);
        let result = self
            .runtime
            .apply_to_exact_pool_publication(pool_generation, &pool, || async move {
                match prepared {
                    Ok(prepared) => applying_pool.apply_prepared_prompt_exact(prepared).await,
                    Err(error) => Err(error),
                }
            })
            .await
            .ok_or(PublishedPromptCallError::Unavailable)?;
        result.map_err(|error| match error {
            ExactPromptCallError::Unavailable => PublishedPromptCallError::Unavailable,
            ExactPromptCallError::QueueUnavailable => PublishedPromptCallError::QueueUnavailable,
            ExactPromptCallError::Upstream => PublishedPromptCallError::Upstream,
            ExactPromptCallError::Timeout => PublishedPromptCallError::Timeout,
            ExactPromptCallError::Cancelled => PublishedPromptCallError::Cancelled,
        })
    }

    /// Execute a caller-selected exact Tool target while the expected pool
    /// publication remains current. Generations are observations, not grants;
    /// this method performs no identity, Project, destructive, or admin policy.
    pub async fn execute_published_tool_exact(
        &self,
        pool_generation: PoolPublicationGeneration,
        tool_generation: ToolCatalogGeneration,
        upstream_name: &str,
        native_name: &str,
        params: CallToolRequestParams,
    ) -> Result<CallToolResponse, PublishedToolCallError> {
        let first = self.runtime.published_pool_snapshot();
        if first.generation() != pool_generation {
            return Err(PublishedToolCallError::Unavailable);
        }
        let Some(pool) = first.into_pool() else {
            return Err(PublishedToolCallError::Unavailable);
        };
        let prepared = pool
            .prepare_published_tool_exact(upstream_name, native_name, tool_generation, params)
            .await;
        let publication_error = if matches!(
            prepared,
            Err(ExactToolCallError::Unavailable | ExactToolCallError::QueueUnavailable)
        ) {
            PublishedToolCallError::Unavailable
        } else {
            PublishedToolCallError::AuthorityChanged
        };
        let applying_pool = Arc::clone(&pool);
        let result = self
            .runtime
            .apply_to_exact_pool_publication(pool_generation, &pool, || async move {
                match prepared {
                    Ok(prepared) => applying_pool.apply_prepared_tool_exact(prepared).await,
                    Err(error) => Err(error),
                }
            })
            .await
            .ok_or(publication_error)?;
        result.map_err(|error| match error {
            ExactToolCallError::Unavailable => PublishedToolCallError::Unavailable,
            ExactToolCallError::AuthorityChanged => PublishedToolCallError::AuthorityChanged,
            ExactToolCallError::QueueUnavailable => PublishedToolCallError::QueueUnavailable,
            ExactToolCallError::Mcp(data) => PublishedToolCallError::Mcp(data),
            ExactToolCallError::Transport => PublishedToolCallError::Transport,
            ExactToolCallError::Protocol => PublishedToolCallError::Protocol,
            ExactToolCallError::Timeout => PublishedToolCallError::Timeout,
            ExactToolCallError::Cancelled => PublishedToolCallError::Cancelled,
            ExactToolCallError::InputRequiredRoundsExceeded => {
                PublishedToolCallError::InputRequiredRoundsExceeded
            }
            ExactToolCallError::Other => PublishedToolCallError::Other,
            ExactToolCallError::TooLarge => PublishedToolCallError::TooLarge,
        })
    }

    /// Read a caller-selected exact Resource target only while the manager
    /// still publishes the caller's expected pool revision.
    ///
    /// Pool and Resource generations are observations, not capabilities. This
    /// method validates publication/catalog/connection freshness but performs
    /// no Project, route, Loadout, identity, or permission authorization.
    pub async fn execute_published_resource_exact(
        &self,
        pool_generation: PoolPublicationGeneration,
        resource_generation: ResourceCatalogGeneration,
        upstream_name: &str,
        native_uri: &str,
        params: ReadResourceRequestParams,
    ) -> Result<ReadResourceResult, PublishedResourceReadError> {
        let first = self.runtime.published_pool_snapshot();
        if first.generation() != pool_generation {
            return Err(PublishedResourceReadError::Unavailable);
        }
        let Some(pool) = first.into_pool() else {
            return Err(PublishedResourceReadError::Unavailable);
        };
        let prepared = pool
            .prepare_published_resource_exact(
                upstream_name,
                native_uri,
                resource_generation,
                params,
            )
            .await;
        let applying_pool = Arc::clone(&pool);
        let result = self
            .runtime
            .apply_to_exact_pool_publication(pool_generation, &pool, || async move {
                match prepared {
                    Ok(prepared) => applying_pool.apply_prepared_resource_exact(prepared).await,
                    Err(error) => Err(error),
                }
            })
            .await
            .ok_or(PublishedResourceReadError::Unavailable)?;
        result.map_err(|error| match error {
            ExactResourceReadError::Unavailable => PublishedResourceReadError::Unavailable,
            ExactResourceReadError::QueueUnavailable => {
                PublishedResourceReadError::QueueUnavailable
            }
            ExactResourceReadError::Upstream => PublishedResourceReadError::Upstream,
            ExactResourceReadError::Timeout => PublishedResourceReadError::Timeout,
            ExactResourceReadError::Cancelled => PublishedResourceReadError::Cancelled,
            ExactResourceReadError::TooLarge => PublishedResourceReadError::TooLarge,
        })
    }

    /// Clone the config and pool from one published gateway revision.
    pub(crate) async fn published_config_and_pool(
        &self,
    ) -> (GatewayConfig, Option<Arc<UpstreamPool>>) {
        let _publication = self.publication_barrier.read().await;
        let config = self.config.read().await.clone();
        let pool = self.runtime.current_pool_sync();
        (config, pool)
    }

    /// Build a base [`UpstreamPool`] wired with the manager's OAuth client
    /// cache (when present), the given upstream request timeout, and the
    /// (longer) relay timeout used by the elicitation-relay path.
    ///
    /// Collapses the pool-construction skeleton previously duplicated across
    /// `pool_lifecycle`, `views`, `code_mode_runtime`, and `oauth_lifecycle`.
    pub(crate) fn new_base_pool(
        &self,
        request_timeout: std::time::Duration,
        relay_timeout: std::time::Duration,
        auto_reconnect: bool,
    ) -> UpstreamPool {
        let pool = match &self.oauth_client_cache {
            Some(cache) => UpstreamPool::new().with_oauth_client_cache(cache.clone()),
            None => UpstreamPool::new(),
        }
        .with_request_timeout(request_timeout)
        .with_relay_timeout(relay_timeout)
        .with_auto_reconnect(auto_reconnect)
        .with_usage_store(self.usage_store.clone())
        .with_header_recovery_metrics_store(self.header_recovery_metrics_store.clone())
        .with_rolling_source(self.rolling_upstream_source.clone());
        let pool = match &self.task_route_store {
            Some(store) => pool.with_task_route_store(Arc::clone(store)),
            None => pool,
        };
        // Propagate the in-process connector so pools built on reload, lazy
        // dispatch, OAuth lifecycle, and ephemeral gateway.test can register
        // builtin service peers. Before this, the field was write-only and
        // in-process registration silently died on the first full pool
        // rebuild (review finding on lab-48z4k).
        match &self.in_process_connector {
            Some(connector) => pool.with_in_process_connector(connector.clone()),
            None => pool,
        }
    }

    #[doc(hidden)]
    pub async fn replace_config_for_tests(
        &self,
        upstream: Vec<labby_runtime::gateway_config::UpstreamConfig>,
    ) {
        self.seed_config_unchecked_for_tests(GatewayConfig {
            upstream,
            ..GatewayConfig::default()
        })
        .await;
    }
}

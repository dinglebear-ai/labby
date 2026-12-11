//! Read-only inspection surface: `list`, `get`, `status`, `test`, discovered
//! tool/resource/prompt views, surface gating checks, and client config export.

use crate::gateway::SHARED_GATEWAY_OAUTH_SUBJECT;
use crate::gateway::params::GatewayEnrichmentScope;
use crate::gateway::projection::*;
use crate::gateway::types::{
    GatewayRuntimeView, GatewayToolExposureRowView, GatewayView, McpClientConfigView,
    McpClientTransportType,
};
use crate::gateway::view_models::ServerView;
use crate::upstream::pool::in_process_upstream_name;
use futures::FutureExt;
use labby_runtime::error::ToolError;
use labby_runtime::gateway_config::UpstreamConfig;

use super::GatewayManager;
use super::virtual_servers::find_virtual_server;

const WARNING_UNKNOWN_SERVICE: &str = "unknown_service";

async fn await_fleet_refresh(
    task: &mut tokio::task::JoinHandle<Result<(), &'static str>>,
    timeout: std::time::Duration,
) -> Result<(), ToolError> {
    match tokio::time::timeout(timeout, task).await {
        Ok(Ok(result)) => result.map_err(ToolError::internal_message),
        Ok(Err(error)) => {
            tracing::error!(%error, "gateway fleet catalog refresh task failed");
            Err(ToolError::internal_message(
                "gateway fleet catalog refresh task failed",
            ))
        }
        Err(_) => {
            tracing::info!(
                surface = "dispatch",
                service = "gateway",
                action = "gateway.status.refresh",
                timeout_ms = timeout.as_millis(),
                "gateway fleet catalog refresh continuing in background"
            );
            Ok(())
        }
    }
}

fn find_virtual_server_for_service<'a>(
    virtual_servers: &'a [labby_runtime::gateway_config::VirtualServerConfig],
    service: &str,
) -> Option<&'a labby_runtime::gateway_config::VirtualServerConfig> {
    virtual_servers
        .iter()
        .find(|server| server.service == service || server.id == service)
}

/// Effective MCP exposure for a registered built-in service. Absence remains
/// distinct from an explicitly hidden virtual server; non-empty allowlists
/// retain the implicit `help` and `schema` compatibility actions.
pub(super) enum McpServicePolicy<'a> {
    Absent,
    Hidden,
    Unrestricted,
    Allowlisted(&'a [String]),
}

pub(super) fn mcp_service_policy_for_config<'a>(
    virtual_servers: &'a [labby_runtime::gateway_config::VirtualServerConfig],
    service: &str,
) -> McpServicePolicy<'a> {
    let Some(server) = find_virtual_server_for_service(virtual_servers, service) else {
        return McpServicePolicy::Absent;
    };
    if !server.enabled || !server.surfaces.mcp {
        return McpServicePolicy::Hidden;
    }
    match server.mcp_policy.as_ref() {
        Some(policy) if !policy.allowed_actions.is_empty() => {
            McpServicePolicy::Allowlisted(&policy.allowed_actions)
        }
        _ => McpServicePolicy::Unrestricted,
    }
}

impl GatewayManager {
    /// Live inbound MCP client/session list — see
    /// `labby_runtime::client_registry` for the best-effort/pruning caveat.
    /// Empty when no transport has wired `with_client_registry`.
    pub async fn clients(
        &self,
    ) -> Result<Vec<crate::gateway::types::GatewayClientView>, ToolError> {
        Ok(self
            .client_registry
            .list()
            .await
            .into_iter()
            .map(|client| crate::gateway::types::GatewayClientView {
                subject: client.subject_tag,
                authorized_client_id: client.authorized_client_id,
                client_name: client.client_name,
                client_version: client.client_version,
                transport: client.transport,
                connected_at: client.connected_at,
                last_seen_at: client.last_seen_at,
                observation_count: client.observation_count,
                network_origin: client.network_origin,
                user_agent: client.user_agent,
            })
            .collect())
    }

    pub async fn refresh_gateway_status_catalog(
        &self,
        scope: &GatewayEnrichmentScope,
        name: Option<&str>,
    ) -> Result<(), ToolError> {
        if name.is_none() {
            // A fleet refresh can outlive the API response budget when dozens
            // of remote and stdio upstreams are discovered with bounded
            // concurrency. Keep the owned task alive after returning the
            // current partial snapshot instead of cancelling all remaining
            // discovery work at the response deadline.
            let refresh_key = format!(
                "{:?}\0{:?}",
                scope.route_visible_upstreams, scope.oauth_subject
            );
            if self
                .mcp_catalog_refresh_failures
                .lock()
                .await
                .remove(&refresh_key)
            {
                tracing::warn!(
                    surface = "dispatch",
                    service = "gateway",
                    action = "gateway.status.refresh",
                    "retrying gateway catalog refresh after a terminal failure"
                );
            }
            if !self
                .mcp_catalog_refresh_inflight
                .lock()
                .await
                .insert(refresh_key.clone())
            {
                tracing::debug!(
                    surface = "dispatch",
                    service = "gateway",
                    action = "gateway.status.refresh",
                    "gateway fleet catalog refresh already in progress"
                );
                return Ok(());
            };
            let manager = self.clone();
            let scope = scope.clone();
            let mut refresh = tokio::spawn(async move {
                let (cfg, pool) = manager.published_config_and_pool().await;
                let outcome = std::panic::AssertUnwindSafe(manager.refresh_mcp_runtime_catalog(
                    &cfg,
                    pool.as_deref(),
                    scope.route_visible_upstreams.as_ref(),
                    scope.oauth_subject.as_deref(),
                ))
                .catch_unwind()
                .await;
                manager
                    .mcp_catalog_refresh_inflight
                    .lock()
                    .await
                    .remove(&refresh_key);
                if outcome.is_err() {
                    manager
                        .mcp_catalog_refresh_failures
                        .lock()
                        .await
                        .insert(refresh_key);
                    tracing::error!(
                        surface = "dispatch",
                        service = "gateway",
                        action = "gateway.status.refresh",
                        "gateway fleet catalog refresh panicked"
                    );
                    return Err("catalog refresh panicked");
                }
                Ok(())
            });
            let (cfg, _) = self.published_config_and_pool().await;
            let timeout = super::super::runtime::mcp_runtime_warm_timeout(&cfg);
            return await_fleet_refresh(&mut refresh, timeout).await;
        }

        let (cfg, pool) = self.published_config_and_pool().await;
        let allowed_upstreams = match (scope.route_visible_upstreams.as_ref(), name) {
            (Some(allowed), Some(name)) => Some(
                allowed
                    .iter()
                    .filter(|upstream| upstream.as_str() == name)
                    .cloned()
                    .collect(),
            ),
            (Some(allowed), None) => Some(allowed.clone()),
            (None, Some(name)) => Some(std::iter::once(name.to_owned()).collect()),
            (None, None) => None,
        };
        self.refresh_mcp_runtime_catalog_bounded(
            &cfg,
            pool.as_deref(),
            allowed_upstreams.as_ref(),
            scope.oauth_subject.as_deref(),
            "gateway.status.refresh",
        )
        .await;
        Ok(())
    }

    pub async fn list(&self) -> Result<Vec<ServerView>, ToolError> {
        self.list_scoped(&GatewayEnrichmentScope::default()).await
    }

    pub async fn list_scoped(
        &self,
        scope: &GatewayEnrichmentScope,
    ) -> Result<Vec<ServerView>, ToolError> {
        let (cfg, pool) = self.published_config_and_pool().await;
        // Inspection must remain side-effect free. Project whatever the runtime
        // has already observed; callers that need fresh discovery use the
        // explicit status refresh or per-upstream test/reload actions.
        let mut views = Vec::with_capacity(cfg.upstream.len() + cfg.virtual_servers.len());
        for upstream in &cfg.upstream {
            views.push(
                scoped_server_view(pool.as_deref(), upstream, scope.oauth_subject.as_deref()).await,
            );
        }
        for virtual_server in &cfg.virtual_servers {
            let peer_name = in_process_upstream_name(&virtual_server.service);
            let summary = upstream_summary(pool.as_deref(), &peer_name).await;
            let last_error = operator_visible_upstream_error(match pool.as_deref() {
                Some(pool) => pool.upstream_last_error(&peer_name).await,
                None => None,
            });
            views.push(server_view_from_virtual_server(
                virtual_server,
                summary,
                last_error,
                None,
                self.builtin_service_registry().as_ref(),
            ));
        }
        if let Some(visible) = scope.route_visible_upstreams.as_ref() {
            views.retain(|view| view.source == "custom_gateway" && visible.contains(&view.id));
        }
        let unknown_service_count = degraded_server_warning_count(&views, WARNING_UNKNOWN_SERVICE);
        if unknown_service_count > 0 {
            tracing::warn!(
                action = "gateway.list",
                unknown_service_count,
                "gateway list returned degraded rows with unknown services"
            );
        }
        Ok(views)
    }

    /// Cache-only single-server projection under the same scope as list and status.
    pub async fn get_server_scoped(
        &self,
        id: &str,
        scope: &GatewayEnrichmentScope,
    ) -> Result<ServerView, ToolError> {
        scope.ensure_visible(id)?;
        let (cfg, pool) = self.published_config_and_pool().await;
        if let Some(upstream) = cfg.upstream.iter().find(|upstream| upstream.name == id) {
            return Ok(scoped_server_view(
                pool.as_deref(),
                upstream,
                scope.oauth_subject.as_deref(),
            )
            .await);
        }
        self.get_server(id).await
    }

    pub async fn get_server(&self, id: &str) -> Result<ServerView, ToolError> {
        let (cfg, pool) = self.published_config_and_pool().await;

        if let Some(upstream) = cfg.upstream.iter().find(|upstream| upstream.name == id) {
            return Ok(server_view_from_upstream(pool.as_deref(), upstream).await);
        }

        let virtual_server = find_virtual_server(&cfg, id)?;
        let peer_name = in_process_upstream_name(&virtual_server.service);
        let summary = upstream_summary(pool.as_deref(), &peer_name).await;
        let last_error = operator_visible_upstream_error(match pool.as_deref() {
            Some(pool) => pool.upstream_last_error(&peer_name).await,
            None => None,
        });
        Ok(server_view_from_virtual_server(
            virtual_server,
            summary,
            last_error,
            None,
            self.builtin_service_registry().as_ref(),
        ))
    }

    pub async fn get(&self, name: &str) -> Result<GatewayView, ToolError> {
        let (cfg, pool) = self.published_config_and_pool().await;
        let code_mode = cfg.code_mode.clone();
        let upstream = cfg
            .upstream
            .iter()
            .find(|u| u.name == name)
            .ok_or_else(|| ToolError::Sdk {
                sdk_kind: "not_found".to_string(),
                message: format!("gateway `{name}` not found"),
            })?
            .clone();
        Ok(GatewayView {
            config: config_view(&upstream, &code_mode),
            runtime: runtime_view(pool.as_deref(), &upstream.name, None).await,
            enrichment_suggestion: None,
            enrichment_suggestion_error: None,
        })
    }

    pub async fn get_scoped(
        &self,
        name: &str,
        scope: &GatewayEnrichmentScope,
    ) -> Result<GatewayView, ToolError> {
        scope.ensure_visible(name)?;
        let (cfg, pool) = self.published_config_and_pool().await;
        let upstream = cfg
            .upstream
            .iter()
            .find(|upstream| upstream.name == name)
            .ok_or_else(|| ToolError::Sdk {
                sdk_kind: "not_found".to_owned(),
                message: format!("gateway `{name}` not found"),
            })?;
        Ok(GatewayView {
            config: config_view(upstream, &cfg.code_mode),
            runtime: scoped_runtime_view(pool.as_deref(), upstream, scope.oauth_subject.as_deref())
                .await,
            enrichment_suggestion: None,
            enrichment_suggestion_error: None,
        })
    }

    pub async fn surface_enabled_for_service(&self, service: &str, surface: &str) -> bool {
        let registered = self.registered_service_meta(service).is_some();
        if surface != "mcp" && !registered {
            return true;
        }
        let cfg = self.config.read().await;
        let Some(virtual_server) = find_virtual_server_for_service(&cfg.virtual_servers, service)
        else {
            return surface != "mcp" || !registered;
        };

        if !virtual_server.enabled {
            return false;
        }

        match surface {
            "cli" => virtual_server.surfaces.cli,
            "api" => virtual_server.surfaces.api,
            "mcp" => virtual_server.surfaces.mcp,
            "webui" => virtual_server.surfaces.webui,
            _ => false,
        }
    }

    pub async fn allowed_mcp_actions_for_service(&self, service: &str) -> Option<Vec<String>> {
        let cfg = self.config.read().await;
        match mcp_service_policy_for_config(&cfg.virtual_servers, service) {
            McpServicePolicy::Absent => None,
            McpServicePolicy::Hidden => Some(Vec::new()),
            McpServicePolicy::Unrestricted => None,
            McpServicePolicy::Allowlisted(actions) => {
                let mut allowed = vec!["help".to_string(), "schema".to_string()];
                allowed.extend(actions.iter().cloned());
                Some(allowed)
            }
        }
    }

    pub async fn mcp_action_allowed_for_service(&self, service: &str, action: &str) -> bool {
        let cfg = self.config.read().await;
        match mcp_service_policy_for_config(&cfg.virtual_servers, service) {
            McpServicePolicy::Absent => true,
            McpServicePolicy::Hidden => false,
            McpServicePolicy::Unrestricted => true,
            McpServicePolicy::Allowlisted(actions) => {
                matches!(action, "help" | "schema")
                    || actions.iter().any(|allowed| allowed == action)
            }
        }
    }

    pub async fn status(&self, name: Option<&str>) -> Result<Vec<GatewayRuntimeView>, ToolError> {
        self.status_scoped(name, &GatewayEnrichmentScope::default())
            .await
    }

    pub async fn status_scoped(
        &self,
        name: Option<&str>,
        scope: &GatewayEnrichmentScope,
    ) -> Result<Vec<GatewayRuntimeView>, ToolError> {
        if let Some(name) = name {
            scope.ensure_visible(name)?;
        }
        let (cfg, pool) = self.published_config_and_pool().await;
        let upstreams: Vec<UpstreamConfig> = cfg
            .upstream
            .iter()
            .filter(|upstream| {
                name.is_none_or(|needle| needle == upstream.name)
                    && scope
                        .route_visible_upstreams
                        .as_ref()
                        .is_none_or(|visible| visible.contains(&upstream.name))
            })
            .cloned()
            .collect();
        // P-M8: use the cached prompt-ownership snapshot instead of a live
        // prompts/list fan-out on every status poll (mirrors the resources fix
        // for lab-mzm2 — same pattern, same rationale).
        let prompt_owners = match pool.as_deref() {
            Some(p) => Some(p.cached_prompt_ownership_map().await),
            None => None,
        };
        let mut items = Vec::new();
        for upstream in &upstreams {
            items.push(if upstream.oauth.is_some() {
                scoped_runtime_view(pool.as_deref(), upstream, scope.oauth_subject.as_deref()).await
            } else {
                runtime_view(pool.as_deref(), &upstream.name, prompt_owners.as_ref()).await
            });
        }
        Ok(items)
    }

    pub async fn test(
        &self,
        spec_or_name: Result<&UpstreamConfig, &str>,
    ) -> Result<GatewayRuntimeView, ToolError> {
        let upstream = match spec_or_name {
            Ok(spec) => spec.clone(),
            Err(name) => {
                let cfg = self.config.read().await;
                cfg.upstream
                    .iter()
                    .find(|u| u.name == name)
                    .cloned()
                    .ok_or_else(|| ToolError::Sdk {
                        sdk_kind: "not_found".to_string(),
                        message: format!("gateway `{name}` not found"),
                    })?
            }
        };

        let (request_timeout, relay_timeout) = {
            let cfg = self.config.read().await;
            (cfg.upstream_request_timeout(), cfg.upstream_relay_timeout())
        };
        let pool = self.new_base_pool(request_timeout, relay_timeout, false);
        let registry = self.builtin_service_registry();
        // Bound the future embedded in API/CLI callers and daemon workers.
        // Discovery and projection keep their existing lifecycle and cancellation.
        Box::pin(
            pool.discover_all_for_subject_ephemeral_with_in_process_peers(
                &[upstream.clone()],
                SHARED_GATEWAY_OAUTH_SUBJECT,
                registry.as_ref(),
            ),
        )
        .await;

        let mut view = Box::pin(runtime_view(Some(&pool), &upstream.name, None)).await;
        if upstream.oauth.is_some()
            && let Some(observation) = view.capability_observation.as_mut()
        {
            observation.scope = crate::gateway::view_models::CapabilityObservationScope::Credential;
        }
        pool.drain_for_swap("gateway.test.ephemeral").await;
        Ok(view)
    }

    pub async fn client_config(&self, name: &str) -> Result<McpClientConfigView, ToolError> {
        let upstream = self
            .upstream_config(name)
            .await
            .ok_or_else(|| ToolError::Sdk {
                sdk_kind: "not_found".to_string(),
                message: format!("gateway `{name}` not found"),
            })?;

        if let Some(url) = upstream.url.clone() {
            return Ok(McpClientConfigView {
                name: upstream.name,
                r#type: McpClientTransportType::Http,
                url: Some(url),
                command: None,
                args: None,
                env: None,
            });
        }

        let Some(command) = upstream.command.clone() else {
            return Err(ToolError::Sdk {
                sdk_kind: "invalid_config".to_string(),
                message: format!("gateway `{name}` has neither url nor command configured"),
            });
        };

        Ok(McpClientConfigView {
            name: upstream.name,
            r#type: McpClientTransportType::Stdio,
            url: None,
            command: Some(command),
            args: (!upstream.args.is_empty()).then_some(upstream.args),
            env: None,
        })
    }

    async fn scoped_inventory_source(
        &self,
        name: &str,
        scope: &GatewayEnrichmentScope,
    ) -> Result<
        Option<(
            UpstreamConfig,
            Option<std::sync::Arc<crate::upstream::pool::UpstreamPool>>,
        )>,
        ToolError,
    > {
        scope.ensure_visible(name)?;
        let (cfg, pool) = self.published_config_and_pool().await;
        Ok(cfg
            .upstream
            .iter()
            .find(|config| config.name == name && config.oauth.is_some())
            .cloned()
            .map(|config| (config, pool)))
    }

    /// Inspect only the caller's cached tool rows; schemas are not returned.
    pub async fn discovered_tools_scoped(
        &self,
        name: &str,
        scope: &GatewayEnrichmentScope,
    ) -> Result<Vec<GatewayToolExposureRowView>, ToolError> {
        match self.scoped_inventory_source(name, scope).await? {
            Some((config, Some(pool))) => Ok(pool
                .cached_subject_tool_inventory(&config, scope.oauth_subject.as_deref())
                .await
                .into_iter()
                .map(|row| GatewayToolExposureRowView {
                    name: row.name,
                    description: row.description,
                    exposed: row.exposed,
                    matched_by: row.matched_by,
                })
                .collect()),
            Some((_, None)) => Ok(Vec::new()),
            None => self.discovered_tools(name).await,
        }
    }

    /// Inspect only the caller's cached resource inventory without acquiring a peer.
    pub async fn discovered_resources_scoped(
        &self,
        name: &str,
        scope: &GatewayEnrichmentScope,
    ) -> Result<Vec<String>, ToolError> {
        match self.scoped_inventory_source(name, scope).await? {
            Some((config, Some(pool))) => Ok(pool
                .cached_subject_resource_inventory(&config, scope.oauth_subject.as_deref())
                .await),
            Some((_, None)) => Ok(Vec::new()),
            None => self.discovered_resources(name).await,
        }
    }

    /// Inspect only the caller's cached prompt inventory without acquiring a peer.
    pub async fn discovered_prompts_scoped(
        &self,
        name: &str,
        scope: &GatewayEnrichmentScope,
    ) -> Result<Vec<String>, ToolError> {
        match self.scoped_inventory_source(name, scope).await? {
            Some((config, Some(pool))) => Ok(pool
                .cached_subject_prompt_inventory(&config, scope.oauth_subject.as_deref())
                .await),
            Some((_, None)) => Ok(Vec::new()),
            None => self.discovered_prompts(name).await,
        }
    }

    pub async fn discovered_tools(
        &self,
        name: &str,
    ) -> Result<Vec<GatewayToolExposureRowView>, ToolError> {
        let Some(pool) = self.runtime.current_pool().await else {
            return Ok(Vec::new());
        };

        Ok(pool
            .tool_exposure_rows(name)
            .await
            .into_iter()
            .map(|row| GatewayToolExposureRowView {
                name: row.name,
                description: row.description,
                exposed: row.exposed,
                matched_by: row.matched_by,
            })
            .collect())
    }

    pub async fn discovered_resources(&self, name: &str) -> Result<Vec<String>, ToolError> {
        let Some(pool) = self.runtime.current_pool().await else {
            return Ok(Vec::new());
        };
        // Serve from the cached resource URI snapshot to avoid a live fan-out
        // RPC burst on every admin inspection call (lab-mzm2).
        let all = pool.cached_upstream_resource_uris().await;
        let mut resources: Vec<String> = all
            .into_iter()
            .filter(|(upstream_name, _)| upstream_name == name)
            .flat_map(|(_, uris)| uris)
            .collect();
        resources.sort();
        Ok(resources)
    }

    pub async fn discovered_prompts(&self, name: &str) -> Result<Vec<String>, ToolError> {
        let Some(pool) = self.runtime.current_pool().await else {
            return Ok(Vec::new());
        };
        // Serve from the cached prompt name snapshot to avoid a live fan-out
        // RPC burst on every admin inspection call (lab-mzm2).
        let all = pool.cached_upstream_prompt_names_by_upstream().await;
        let mut prompts: Vec<String> = all
            .into_iter()
            .filter(|(upstream_name, _)| upstream_name == name)
            .flat_map(|(_, names)| names)
            .collect();
        prompts.sort();
        Ok(prompts)
    }

    pub async fn gateway_servers_doc(&self) -> Result<serde_json::Value, ToolError> {
        self.gateway_servers_doc_scoped(&GatewayEnrichmentScope::default())
            .await
    }

    pub async fn gateway_servers_doc_scoped(
        &self,
        scope: &GatewayEnrichmentScope,
    ) -> Result<serde_json::Value, ToolError> {
        let Some(pool) = self.runtime.current_pool().await else {
            return Err(ToolError::Sdk {
                sdk_kind: "not_found".to_string(),
                message: "upstream pool not configured".to_string(),
            });
        };
        let mut document = pool
            .gateway_servers_doc_allowed(scope.route_visible_upstreams.as_ref())
            .await;
        let oauth_upstreams: std::collections::BTreeSet<String> = self
            .oauth_upstream_configs()
            .await
            .into_iter()
            .map(|config| config.name)
            .collect();
        if let Some(servers) = document
            .get_mut("servers")
            .and_then(serde_json::Value::as_array_mut)
        {
            for server in servers {
                let Some(name) = server.get("name").and_then(serde_json::Value::as_str) else {
                    continue;
                };
                if oauth_upstreams.contains(name)
                    && let Some(row) = server.as_object_mut()
                {
                    // OAuth tools are intentionally absent from the shared
                    // catalog. A zero/healthy row is therefore misleading:
                    // discovery must use gateway.schema with this request's
                    // verified subject.
                    row.insert("tool_count".to_string(), serde_json::Value::Null);
                    row.insert(
                        "tool_health".to_string(),
                        serde_json::Value::String("not_probed".to_string()),
                    );
                    row.insert(
                        "discovery_mode".to_string(),
                        serde_json::Value::String("request_scoped".to_string()),
                    );
                }
            }
        }
        Ok(document)
    }

    pub async fn gateway_server_schema(&self, name: &str) -> Result<serde_json::Value, ToolError> {
        self.gateway_server_schema_scoped(name, &GatewayEnrichmentScope::default())
            .await
    }

    pub async fn gateway_server_schema_scoped(
        &self,
        name: &str,
        scope: &GatewayEnrichmentScope,
    ) -> Result<serde_json::Value, ToolError> {
        let Some(pool) = self.runtime.current_pool().await else {
            return Err(ToolError::Sdk {
                sdk_kind: "not_found".to_string(),
                message: "upstream pool not configured".to_string(),
            });
        };
        scope.ensure_visible(name)?;
        if let Some(config) = self.oauth_upstream_config(name).await {
            let subject = scope
                .oauth_subject
                .as_deref()
                .ok_or_else(|| ToolError::Sdk {
                    sdk_kind: "auth_failed".to_string(),
                    message: format!(
                        "upstream `{name}` requires an authenticated subject for schema discovery"
                    ),
                })?;
            return pool
                .subject_scoped_gateway_server_schema(&config, subject)
                .await;
        }
        pool.gateway_server_schema_allowed(name, scope.route_visible_upstreams.as_ref())
            .await
            .ok_or_else(|| ToolError::Sdk {
                sdk_kind: "not_found".to_string(),
                message: format!("unknown upstream: {name}"),
            })
    }
}

#[cfg(test)]
#[tokio::test]
async fn fleet_refresh_reports_the_worker_failure() {
    let mut failed = tokio::spawn(async { Err("catalog refresh panicked") });
    let error = await_fleet_refresh(&mut failed, std::time::Duration::from_secs(5))
        .await
        .unwrap_err();
    assert!(error.to_string().contains("catalog refresh panicked"));
    let mut cancelled = tokio::spawn(std::future::pending());
    cancelled.abort();
    assert!(
        await_fleet_refresh(&mut cancelled, std::time::Duration::from_secs(5))
            .await
            .is_err()
    );
}

//! Config reads/writes for upstream entries: `add`, `batch_add`, `update`,
//! `remove`, service env config, and the code-mode config mutation.

use std::collections::{BTreeMap, BTreeSet};

use tokio::time::Instant;

use crate::gateway::config::{
    default_gateway_bearer_env_name, ensure_no_startup_mounted_subset_depends_on, insert_upstream,
    remove_upstream, tombstone_removed_import, update_upstream, validate_bearer_token_env_name,
    validate_code_mode, validate_upstream,
};
use crate::gateway::config_mutation::read_env_values;
use crate::gateway::params::{
    GatewayEnrichmentScope, GatewayProtectedRouteMutation, GatewayUpdatePatch,
};
use crate::gateway::projection::*;
use crate::gateway::types::{
    GatewayCatalogDiff, GatewayRuntimeView, GatewayView, ServiceConfigView,
};
use crate::upstream::types::UpstreamRuntimeOwner;
use labby_runtime::catalog_notify::{
    SOURCE_GATEWAY_CODE_MODE_SET, SOURCE_GATEWAY_MCP_APPS_SET, SOURCE_MCP_CALL_MCP_APP,
};
use labby_runtime::error::ToolError;
use labby_runtime::gateway_config::{CodeModeConfig, GatewayConfig, McpAppsConfig, UpstreamConfig};

use super::GatewayManager;
use super::secret_env::{
    CredentialWrites, SecretValues, credentials_of_others, free_credential_name,
    stage_secret_values,
};

const MAX_BATCH_ENRICHMENT_SUGGESTIONS: usize = 10;

/// Outcome of a `batch_add` call.
///
/// `views` contains one [`GatewayView`] for each spec that was successfully
/// inserted. `errors` contains `(name, error)` pairs for every spec that
/// failed validation or insertion.
#[derive(Debug, Default)]
pub struct BatchAddOutcome {
    pub views: Vec<GatewayView>,
    pub errors: Vec<(String, ToolError)>,
}

impl GatewayManager {
    /// Return the resolved canonical public URL pair for the app and MCP gateway.
    ///
    /// Merges env vars over config file over legacy `[auth].public_url` field.
    pub fn public_urls(&self) -> labby_runtime::gateway_config::ResolvedPublicUrls {
        self.store.public_urls()
    }

    pub async fn get_service_config(&self, service: &str) -> Result<ServiceConfigView, ToolError> {
        let meta =
            self.registered_service_meta(service)
                .ok_or_else(|| ToolError::InvalidParam {
                    message: format!("unknown service `{service}`"),
                    param: "service".to_string(),
                })?;
        let values = read_env_values(&self.env_path())?;
        Ok(service_config_view(meta, &values))
    }

    pub async fn set_service_config(
        &self,
        service: &str,
        values: &BTreeMap<String, String>,
    ) -> Result<ServiceConfigView, ToolError> {
        let meta =
            self.registered_service_meta(service)
                .ok_or_else(|| ToolError::InvalidParam {
                    message: format!("unknown service `{service}`"),
                    param: "service".to_string(),
                })?;

        for field in values.keys() {
            let valid = meta
                .required_env
                .iter()
                .chain(meta.optional_env.iter())
                .any(|env| env.name == field);
            if !valid {
                return Err(ToolError::InvalidParam {
                    message: format!("field `{field}` is not valid for service `{service}`"),
                    param: "values".to_string(),
                });
            }
        }

        let _mutation_guard = self.acquire_config_mutation().await?;
        // The host store owns env-file backup/atomic-write semantics and any
        // cached service-client refresh; the manager only validates + delegates.
        if !values.is_empty() {
            self.store.persist_service_env(service, values).await?;
        }

        let values = read_env_values(&self.env_path())?;
        Ok(service_config_view(meta, &values))
    }

    /// Return a snapshot of the current gateway config (read-only).
    pub async fn current_config(&self) -> GatewayConfig {
        self.config.read().await.clone()
    }

    /// Nonblocking upstream snapshot for synchronous capability discovery.
    /// A configuration transaction holding the lock yields no snapshot so
    /// callers can withhold optional capabilities until publication completes.
    #[must_use]
    pub fn upstream_config_snapshot(&self) -> Option<Vec<UpstreamConfig>> {
        self.config
            .try_read()
            .ok()
            .map(|config| config.upstream.clone())
    }

    /// Return the configured upstream names without cloning the full gateway config.
    pub async fn upstream_names(&self) -> BTreeSet<String> {
        self.config
            .read()
            .await
            .upstream
            .iter()
            .map(|upstream| upstream.name.clone())
            .collect()
    }

    /// Return the current visibility switches for Labby-owned MCP Apps.
    pub async fn mcp_apps_config(&self) -> McpAppsConfig {
        self.config.read().await.mcp_apps
    }

    /// The skills and snippets with an entry of their own in the prompt menu.
    pub async fn prompt_menu(&self) -> Vec<String> {
        self.config.read().await.gateway.prompt_menu.clone()
    }

    /// Every configured upstream, enabled or not, in configuration order.
    /// Callers apply their own route, credential and enablement filters.
    pub async fn upstream_configs(&self) -> Vec<UpstreamConfig> {
        self.config.read().await.upstream.clone()
    }

    pub async fn upstream_config(&self, name: &str) -> Option<UpstreamConfig> {
        self.config
            .read()
            .await
            .upstream
            .iter()
            .find(|upstream| upstream.name == name)
            .cloned()
    }

    pub async fn add(
        &self,
        spec: UpstreamConfig,
        bearer_token_value: Option<String>,
        origin: Option<&str>,
        owner: Option<UpstreamRuntimeOwner>,
    ) -> Result<GatewayView, ToolError> {
        self.add_scoped(
            spec,
            bearer_token_value,
            origin,
            owner,
            GatewayEnrichmentScope::default(),
        )
        .await
    }

    pub(crate) async fn add_scoped(
        &self,
        spec: UpstreamConfig,
        bearer_token_value: Option<String>,
        origin: Option<&str>,
        owner: Option<UpstreamRuntimeOwner>,
        enrichment_scope: GatewayEnrichmentScope,
    ) -> Result<GatewayView, ToolError> {
        self.add_scoped_with_route(
            spec,
            bearer_token_value,
            SecretValues::default(),
            origin,
            owner,
            enrichment_scope,
            None,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn add_scoped_with_route(
        &self,
        mut spec: UpstreamConfig,
        bearer_token_value: Option<String>,
        secrets: SecretValues,
        origin: Option<&str>,
        owner: Option<UpstreamRuntimeOwner>,
        enrichment_scope: GatewayEnrichmentScope,
        protected_route: Option<GatewayProtectedRouteMutation>,
    ) -> Result<GatewayView, ToolError> {
        let started = Instant::now();
        let spec_name = spec.name.clone();

        let mut view = {
            let _mutation_guard = self.acquire_config_mutation().await?;
            let previous = self.load_config_for_mutation().await?;
            let mut cfg = previous.clone();

            // Trim and validate bearer_token_env unconditionally so whitespace typos
            // are caught before they silently fail env-var lookup later.
            if let Some(ref env_name) = spec.bearer_token_env {
                let trimmed = env_name.trim().to_string();
                validate_bearer_token_env_name(&trimmed)?;
                spec.bearer_token_env = Some(trimmed);
            }

            // A value written here must not replace one that another server reads.
            let taken = credentials_of_others(&cfg, &spec.name);
            spec.secret_env.retain(|child, credential| {
                !secrets.env.contains_key(child) || !taken.contains(credential)
            });
            let raw_credentials = stage_secret_values(&mut spec, secrets, &taken)?;
            let credential = if let Some(token_value) = bearer_token_value.as_deref().map(str::trim)
                && !token_value.is_empty()
            {
                let env_name = resolve_gateway_bearer_env_name(
                    &spec.name,
                    spec.bearer_token_env.as_deref(),
                    &taken,
                )?;
                spec.bearer_token_env = Some(env_name.clone());
                insert_upstream(&mut cfg, spec.clone())?;
                Some((env_name, token_value.to_string()))
            } else {
                insert_upstream(&mut cfg, spec.clone())?;
                None
            };
            let credentials = CredentialWrites {
                bearer: credential,
                raw: raw_credentials,
            };

            if let Some(change) = protected_route.as_ref() {
                self.apply_protected_route_save(&mut cfg, change).await?;
            }

            // Log only after validation (inside insert_upstream) has passed so
            // spec.name is confirmed well-formed before it enters any log sink.
            tracing::info!(
                surface = "dispatch",
                service = "gateway",
                action = "gateway.add",
                event = "install.start",
                phase = "start",
                gateway = %spec.name,
                target = ?redacted_gateway_target(&spec),
                "gateway reconcile"
            );
            let diff = self
                .commit_config_and_reload_with_credential(
                    _mutation_guard,
                    previous,
                    cfg,
                    origin,
                    owner,
                    credentials,
                )
                .await?;
            tracing::info!(
                surface = "dispatch",
                service = "gateway",
                action = "gateway.add",
                event = "install.finish",
                phase = "finish",
                gateway = %spec.name,
                target = ?redacted_gateway_target(&spec),
                tools_changed = diff.tools_changed,
                resources_changed = diff.resources_changed,
                prompts_changed = diff.prompts_changed,
                elapsed_ms = started.elapsed().as_millis(),
                "gateway reconcile"
            );

            self.get(&spec_name).await?
        };
        let (suggestion, suggestion_error) = self
            .preview_enrichment_for_new_upstream(&spec_name, enrichment_scope)
            .await;
        view.enrichment_suggestion = suggestion;
        view.enrichment_suggestion_error = suggestion_error;
        Ok(view)
    }

    /// Add multiple upstream servers in a single config-persist + reload cycle.
    ///
    /// Each spec is validated and inserted individually. Specs that fail validation
    /// are collected into `errors`; specs that succeed populate `views`. If every
    /// spec fails the first error is returned as `Err`. Otherwise, a single
    /// One config-file write plus `reload_with_origin_unlocked` is issued for all successes.
    pub async fn batch_add(
        &self,
        specs: Vec<UpstreamConfig>,
        origin: Option<&str>,
        owner: Option<UpstreamRuntimeOwner>,
    ) -> Result<BatchAddOutcome, ToolError> {
        self.batch_add_scoped(specs, origin, owner, GatewayEnrichmentScope::default())
            .await
    }

    pub(crate) async fn batch_add_scoped(
        &self,
        specs: Vec<UpstreamConfig>,
        origin: Option<&str>,
        owner: Option<UpstreamRuntimeOwner>,
        enrichment_scope: GatewayEnrichmentScope,
    ) -> Result<BatchAddOutcome, ToolError> {
        if specs.is_empty() {
            return Ok(BatchAddOutcome::default());
        }
        let started = std::time::Instant::now();
        let (mut views, errors) = {
            let _mutation_guard = self.acquire_config_mutation().await?;
            let previous = self.load_config_for_mutation().await?;
            let mut cfg = previous.clone();

            let mut added_names = Vec::new();
            let mut errors: Vec<(String, ToolError)> = Vec::new();
            for mut spec in specs {
                // Discovery partitioning precedes this lease. Recheck the
                // latest durable suppression markers before generic insertion
                // (which deliberately clears tombstones for explicit adds).
                if matches!(origin, Some("gateway.import" | "gateway.auto_import"))
                    && cfg.upstream_import_tombstones.iter().any(|tombstone| {
                        crate::gateway::config::tombstone_matches_upstream(tombstone, &spec)
                    })
                {
                    errors.push((
                        spec.name,
                        ToolError::Sdk {
                            sdk_kind: "import_tombstoned".into(),
                            message: "discovered gateway was rejected while import was pending"
                                .into(),
                        },
                    ));
                    continue;
                }
                if let Some(ref env_name) = spec.bearer_token_env {
                    let trimmed = env_name.trim().to_string();
                    if let Err(e) = validate_bearer_token_env_name(&trimmed) {
                        errors.push((spec.name, e));
                        continue;
                    }
                    spec.bearer_token_env = Some(trimmed);
                }
                match insert_upstream(&mut cfg, spec.clone()) {
                    Ok(()) => added_names.push(spec.name),
                    Err(e) => errors.push((spec.name, e)),
                }
            }

            if added_names.is_empty() && !errors.is_empty() {
                if errors
                    .iter()
                    .all(|(_, error)| error.kind() == "import_tombstoned")
                {
                    return Ok(BatchAddOutcome {
                        views: Vec::new(),
                        errors,
                    });
                }
                // Every spec failed — return the first error to the caller.
                return Err(errors.remove(0).1);
            }

            let diff = self
                .commit_config_and_reload(_mutation_guard, previous, cfg, origin, owner)
                .await?;

            tracing::info!(
                surface = "dispatch",
                service = "gateway",
                action = "gateway.import",
                event = "batch_install.finish",
                added = added_names.len(),
                skipped = errors.len(),
                tools_changed = diff.tools_changed,
                elapsed_ms = started.elapsed().as_millis(),
                "gateway batch reconcile"
            );

            let mut views = Vec::new();
            for name in &added_names {
                match self.get(name).await {
                    Ok(view) => views.push(view),
                    Err(err) => errors.push((name.clone(), err)),
                }
            }

            (views, errors)
        };

        let suggestion_names = views
            .iter()
            .take(MAX_BATCH_ENRICHMENT_SUGGESTIONS)
            .map(|view| view.config.name.clone())
            .collect::<Vec<_>>();
        let mut suggestions = Vec::with_capacity(suggestion_names.len());
        for name in suggestion_names {
            suggestions.push(
                self.preview_enrichment_for_new_upstream(&name, enrichment_scope.clone())
                    .await,
            );
        }
        for (view, (suggestion, suggestion_error)) in views.iter_mut().zip(suggestions) {
            view.enrichment_suggestion = suggestion;
            view.enrichment_suggestion_error = suggestion_error;
        }
        Ok(BatchAddOutcome { views, errors })
    }

    pub(crate) async fn update(
        &self,
        name: &str,
        patch: GatewayUpdatePatch,
        bearer_token_value: Option<String>,
        origin: Option<&str>,
        owner: Option<UpstreamRuntimeOwner>,
    ) -> Result<GatewayView, ToolError> {
        self.update_with_route(
            name,
            patch,
            bearer_token_value,
            SecretValues::default(),
            origin,
            owner,
            None,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn update_with_route(
        &self,
        name: &str,
        patch: GatewayUpdatePatch,
        bearer_token_value: Option<String>,
        secrets: SecretValues,
        origin: Option<&str>,
        owner: Option<UpstreamRuntimeOwner>,
        protected_route: Option<GatewayProtectedRouteMutation>,
    ) -> Result<GatewayView, ToolError> {
        let started = Instant::now();
        let mut patch = patch;
        let updated_name = patch.name.clone().unwrap_or_else(|| name.to_string());
        tracing::info!(
            surface = "dispatch",
            service = "gateway",
            action = "gateway.update",
            event = "install.update.start",
            phase = "start",
            gateway = %name,
            new_gateway = %updated_name,
            "gateway reconcile"
        );
        let _mutation_guard = self.acquire_config_mutation().await?;
        let previous = self.load_config_for_mutation().await?;
        let mut cfg = previous.clone();

        // A staged route removal has already left the file but is still mounted.
        if updated_name != name {
            ensure_no_startup_mounted_subset_depends_on(
                &*self.config.read().await,
                name,
                "rename",
            )?;
        }

        // Trim and validate bearer_token_env unconditionally so whitespace typos
        // are caught before they silently fail env-var lookup later.
        if let Some(Some(ref env_name)) = patch.bearer_token_env {
            let trimmed = env_name.trim().to_string();
            validate_bearer_token_env_name(&trimmed)?;
            patch.bearer_token_env = Some(Some(trimmed));
        }

        let credential = if let Some(token_value) = bearer_token_value.as_deref().map(str::trim)
            && !token_value.is_empty()
        {
            // Resolve env var name: prefer patch > existing config > error.
            // Auto-generation is intentionally not used here — callers must be
            // explicit so the stored env name is predictable and auditable. The
            // upstream keeps the name it has; a new one that another upstream
            // reads gets a number, so that its value stays.
            let existing_env = cfg
                .upstream
                .iter()
                .find(|u| u.name == name)
                .and_then(|u| u.bearer_token_env.as_deref());
            let requested_env = patch
                .bearer_token_env
                .as_ref()
                .and_then(|value| value.as_deref());
            let env_name = if let Some(env) = requested_env
                && Some(env) != existing_env
            {
                resolve_gateway_bearer_env_name(
                    name,
                    Some(env),
                    &credentials_of_others(&cfg, name),
                )?
            } else if let Some(existing_env) = existing_env {
                // Only an older Labby gave two upstreams the same usual name.
                let others = credentials_of_others(&cfg, name);
                if existing_env == default_gateway_bearer_env_name(name) {
                    resolve_gateway_bearer_env_name(name, None, &others)?
                } else {
                    existing_env.to_string()
                }
            } else {
                return Err(ToolError::InvalidParam {
                    message: "bearer_token_env is required when providing bearer_token_value: \
                              set bearer_token_env in the patch or ensure the existing gateway \
                              already has one configured"
                        .to_string(),
                    param: "bearer_token_env".to_string(),
                });
            };
            patch.bearer_token_env = Some(Some(env_name.clone()));
            update_upstream(&mut cfg, name, patch)?;
            Some((env_name, token_value.to_string()))
        } else {
            update_upstream(&mut cfg, name, patch)?;
            None
        };
        let raw_credentials = if secrets.is_empty() {
            Vec::new()
        } else {
            let index = cfg
                .upstream
                .iter()
                .position(|upstream| upstream.name == updated_name)
                .ok_or_else(|| ToolError::internal_message("updated gateway is missing"))?;
            let mut upstream = cfg.upstream[index].clone();
            let taken = credentials_of_others(&cfg, &updated_name);
            let writes = stage_secret_values(&mut upstream, secrets, &taken)?;
            validate_upstream(&upstream, &cfg.gateway)?;
            cfg.upstream[index] = upstream;
            writes
        };
        let credentials = CredentialWrites {
            bearer: credential,
            raw: raw_credentials,
        };
        if let Some(change) = protected_route.as_ref() {
            self.apply_protected_route_save(&mut cfg, change).await?;
        }
        // State-setting is idempotent only when both durable and currently
        // published configuration already match. Never skip a credential change
        // or reconciliation of externally changed state. The mutation lease is held.
        let credential_changed = !credentials.is_empty();
        let candidate_value = serde_json::to_value(&cfg)
            .map_err(|_| ToolError::internal_message("Cannot compare gateway configuration"))?;
        let current = self.config.read().await.clone();
        if !credential_changed
            && candidate_value
                == serde_json::to_value(&previous).map_err(|_| {
                    ToolError::internal_message("Cannot compare durable gateway configuration")
                })?
            && candidate_value
                == serde_json::to_value(&current).map_err(|_| {
                    ToolError::internal_message("Cannot compare live gateway configuration")
                })?
        {
            tracing::info!(surface="dispatch",service="gateway",action="gateway.update",event="install.update.finish",phase="finish",gateway=%name,changed=false,elapsed_ms=started.elapsed().as_millis(),"requested gateway state is already applied");
            return self.get(&updated_name).await;
        }
        let diff = self
            .commit_config_and_reload_with_credential(
                _mutation_guard,
                previous,
                cfg,
                origin,
                owner,
                credentials,
            )
            .await?;
        tracing::info!(
            surface = "dispatch",
            service = "gateway",
            action = "gateway.update",
            event = "install.update.finish",
            phase = "finish",
            gateway = %name,
            new_gateway = %updated_name,
            tools_changed = diff.tools_changed,
            resources_changed = diff.resources_changed,
            prompts_changed = diff.prompts_changed,
            elapsed_ms = started.elapsed().as_millis(),
            "gateway reconcile"
        );
        self.get(&updated_name).await
    }

    pub async fn remove(
        &self,
        name: &str,
        origin: Option<&str>,
        owner: Option<UpstreamRuntimeOwner>,
    ) -> Result<GatewayView, ToolError> {
        let started = Instant::now();
        tracing::info!(
            surface = "dispatch",
            service = "gateway",
            action = "gateway.remove",
            event = "remove.start",
            phase = "start",
            gateway = %name,
            "gateway reconcile"
        );
        let _mutation_guard = self.acquire_config_mutation().await?;
        let previous = self.load_config_for_mutation().await?;
        let mut cfg = previous.clone();
        let code_mode = cfg.code_mode.clone();
        ensure_no_startup_mounted_subset_depends_on(&*self.config.read().await, name, "remove")?;
        let removed = remove_upstream(&mut cfg, name)?;
        tombstone_removed_import(&mut cfg, &removed);
        let diff = self
            .commit_config_and_reload(_mutation_guard, previous, cfg, origin, owner)
            .await?;
        tracing::info!(
            surface = "dispatch",
            service = "gateway",
            action = "gateway.remove",
            event = "remove.finish",
            phase = "finish",
            gateway = %name,
            target = ?redacted_gateway_target(&removed),
            tools_changed = diff.tools_changed,
            resources_changed = diff.resources_changed,
            prompts_changed = diff.prompts_changed,
            elapsed_ms = started.elapsed().as_millis(),
            "gateway reconcile"
        );
        Ok(GatewayView {
            config: config_view(&removed, &code_mode),
            runtime: GatewayRuntimeView {
                name: removed.name,
                ..GatewayRuntimeView::default()
            },
            enrichment_suggestion: None,
            enrichment_suggestion_error: None,
        })
    }

    pub async fn set_code_mode_config(
        &self,
        next: CodeModeConfig,
        origin: Option<&str>,
        owner: Option<UpstreamRuntimeOwner>,
    ) -> Result<CodeModeConfig, ToolError> {
        self.update_code_mode_config(|config| *config = next, origin, owner)
            .await
    }

    /// Apply a partial change to the durable Code Mode settings.
    ///
    /// CHANGE edits the settings read under the mutation lease, so overlapping
    /// partial updates each keep the fields the others set. A caller that has
    /// only some fields must use this, never a copy it read earlier.
    pub async fn update_code_mode_config(
        &self,
        change: impl FnOnce(&mut CodeModeConfig),
        origin: Option<&str>,
        owner: Option<UpstreamRuntimeOwner>,
    ) -> Result<CodeModeConfig, ToolError> {
        let _mutation_guard = self.acquire_config_mutation().await?;
        let durable_previous = self.load_config_for_mutation().await?;
        let mut cfg = durable_previous.clone();
        let previous = cfg.code_mode.clone();
        let mut next = previous.clone();
        change(&mut next);
        validate_code_mode(&next)?;
        // The file can be ahead of this process when another writer saved it.
        // What has to change here is measured against the settings in effect.
        let active = self.code_mode_config().await;
        let old_enabled = active.enabled;
        let old_mcp_ui_enabled = active.mcp_ui_enabled;

        if previous == next && active == next {
            return Ok(next);
        }

        let mcp_ui_changed = old_mcp_ui_enabled != next.mcp_ui_enabled;
        let advertised_surface_changed = active.advertised_surface_differs(&next);
        let execution_runtime_changed = active.execution_differs(&next);
        cfg.code_mode = next.clone();

        if execution_runtime_changed {
            // Keep the old in-memory snapshot installed until reload observes it
            // as the "before" side of the visible catalog transition.
            self.commit_config_and_reload(_mutation_guard, durable_previous, cfg, origin, owner)
                .await?;
        } else {
            // Entry-point visibility is transport metadata, not an upstream-pool
            // input. A visibility-only toggle must never cold-connect or rebuild
            // gateway upstreams.
            self.persist_config_owned(_mutation_guard, cfg).await?;
        }

        self.code_mode_app_state.set_enabled(next.mcp_ui_enabled);
        if advertised_surface_changed {
            let notification_source = if origin == Some(SOURCE_MCP_CALL_MCP_APP) {
                SOURCE_MCP_CALL_MCP_APP
            } else {
                SOURCE_GATEWAY_CODE_MODE_SET
            };
            self.notify_catalog_changes(
                &GatewayCatalogDiff {
                    tools_changed: true,
                    resources_changed: mcp_ui_changed,
                    prompts_changed: false,
                },
                notification_source,
            );
        }
        tracing::info!(
            surface = "dispatch",
            service = "gateway",
            action = "gateway.mode_change",
            mode = "code_mode",
            enabled = next.enabled,
            previous = old_enabled,
            mcp_ui_enabled = next.mcp_ui_enabled,
            previous_mcp_ui_enabled = old_mcp_ui_enabled,
            read_tool_enabled = next.read_tool_enabled,
            execution_runtime_changed,
            timeout_ms = next.timeout_ms,
            max_response_bytes = next.max_response_bytes,
            max_response_tokens = next.max_response_tokens,
            max_programmatic_response_bytes = next.max_programmatic_response_bytes,
            "gateway mode changed"
        );
        Ok(self.code_mode_config().await)
    }

    /// Persist one or all Labby-owned MCP App visibility switches without
    /// touching the upstream pool. Code Mode's legacy `mcp_ui_enabled` field
    /// participates in the same transaction so a bulk toggle emits one catalog
    /// notification rather than a burst of per-app changes.
    pub async fn set_mcp_app_visibility(
        &self,
        target: &str,
        enabled: bool,
        origin: Option<&str>,
    ) -> Result<GatewayConfig, ToolError> {
        let _mutation_guard = self.acquire_config_mutation().await?;
        let durable_previous = self.load_config_for_mutation().await?;
        let mut cfg = durable_previous.clone();
        match target {
            "manager" => cfg.mcp_apps.manager = enabled,
            "codemode" => cfg.code_mode.mcp_ui_enabled = enabled,
            "skill_library" => cfg.mcp_apps.skill_library = enabled,
            "gateway_status" => cfg.mcp_apps.gateway_status = enabled,
            "server_logs" => cfg.mcp_apps.server_logs = enabled,
            "add_server" => cfg.mcp_apps.add_server = enabled,
            "settings" => cfg.mcp_apps.settings = enabled,
            "all" => {
                cfg.mcp_apps.manager = enabled;
                cfg.code_mode.mcp_ui_enabled = enabled;
                cfg.mcp_apps.skill_library = enabled;
                cfg.mcp_apps.gateway_status = enabled;
                cfg.mcp_apps.server_logs = enabled;
                cfg.mcp_apps.add_server = enabled;
                cfg.mcp_apps.settings = enabled;
            }
            _ => {
                return Err(ToolError::InvalidParam {
                    message: format!("unsupported MCP App target `{target}`"),
                    param: "target".to_string(),
                });
            }
        }
        let changed = cfg.code_mode.mcp_ui_enabled != durable_previous.code_mode.mcp_ui_enabled
            || cfg.mcp_apps != durable_previous.mcp_apps;
        if !changed {
            return Ok(durable_previous);
        }
        self.persist_config_owned(_mutation_guard, cfg).await?;
        let current = self.current_config().await;
        self.code_mode_app_state
            .set_enabled(current.code_mode.mcp_ui_enabled);
        let notification_source = if origin == Some(SOURCE_MCP_CALL_MCP_APP) {
            SOURCE_MCP_CALL_MCP_APP
        } else {
            SOURCE_GATEWAY_MCP_APPS_SET
        };
        self.notify_catalog_changes(
            &GatewayCatalogDiff {
                tools_changed: true,
                resources_changed: true,
                prompts_changed: false,
            },
            notification_source,
        );
        tracing::info!(
            surface = "dispatch",
            service = "gateway",
            action = "gateway.mcp_apps.set",
            target,
            enabled,
            manager = current.mcp_apps.manager,
            code_mode = current.code_mode.mcp_ui_enabled,
            skill_library = current.mcp_apps.skill_library,
            add_server = current.mcp_apps.add_server,
            server_logs = current.mcp_apps.server_logs,
            gateway_status = current.mcp_apps.gateway_status,
            settings = current.mcp_apps.settings,
            "Labby MCP App visibility changed"
        );
        Ok(current)
    }
}

/// The variable for a new bearer token: the caller's or the usual one, with a
/// number if another upstream reads it (`taken`).
fn resolve_gateway_bearer_env_name(
    gateway_name: &str,
    explicit_env_name: Option<&str>,
    taken: &BTreeSet<String>,
) -> Result<String, ToolError> {
    match explicit_env_name.map(str::trim) {
        Some(name) if !name.is_empty() => {
            validate_bearer_token_env_name(name)?;
            Ok(free_credential_name(taken, |suffix| {
                format!("{name}{suffix}")
            }))
        }
        _ => Ok(free_credential_name(taken, |suffix| {
            default_gateway_bearer_env_name(&format!("{gateway_name}{suffix}"))
        })),
    }
}

//! Serialized, rollback-capable gateway configuration transactions.

use std::sync::Arc;
use std::time::{Duration, Instant};

use fd_lock::RwLock;
use labby_runtime::error::ToolError;
use labby_runtime::gateway_config::{
    GatewayConfig, GatewayLoadoutConfig, ProtectedMcpRouteConfig, ProtectedMcpRouteTarget,
};
use tokio::sync::oneshot;

use crate::gateway::config::load_gateway_config;
use crate::upstream::types::UpstreamRuntimeOwner;

use super::secret_env::CredentialWrites;
use super::{ConfigMutationGuard, GatewayManager};

fn credential_changed_upstreams(
    previous: &GatewayConfig,
    candidate: &GatewayConfig,
    env_name: &str,
    case_insensitive: bool,
) -> Vec<String> {
    candidate
        .upstream
        .iter()
        .chain(previous.upstream.iter())
        .filter(|upstream| {
            upstream
                .bearer_token_env
                .iter()
                .chain(upstream.headers_env.values())
                .chain(upstream.secret_env.values())
                .any(|name| {
                    labby_runtime::helpers::environment_names_equal_with_case(
                        name,
                        env_name,
                        case_insensitive,
                    )
                })
        })
        .map(|upstream| upstream.name.clone())
        .collect()
}

/// Custom-header and secret stdio env credentials can change the upstream
/// identity independently of its bearer token. Until retained-task authority
/// includes their value digest, conservatively revoke tasks on managed writes
/// to any referenced key.
fn header_credential_requires_task_revocation(
    upstream: &labby_runtime::gateway_config::UpstreamConfig,
    env_name: &str,
    case_insensitive: bool,
) -> bool {
    upstream
        .headers_env
        .values()
        .chain(upstream.secret_env.values())
        .any(|name| {
            labby_runtime::helpers::environment_names_equal_with_case(
                name,
                env_name,
                case_insensitive,
            )
        })
}

/// Longest a caller waits for the gateway configuration-mutation lease before
/// failing as `service_unavailable`. The longest legitimate holder observed is
/// `gateway.add` of a stdio upstream whose child never answers the handshake:
/// its spawn, discovery timeout and lifecycle-compatibility retry keep the
/// lease for about a minute. Twice that lets every such holder finish while a
/// caller behind a truly wedged holder still gets an answer instead of parking
/// forever.
pub(crate) const CONFIG_MUTATION_WAIT: Duration = Duration::from_mins(2);

/// Project durable desired config onto what this running process can honestly
/// claim is live without a restart.
///
/// Protected gateway-subset routes are mounted by the host router at process
/// startup, and Loadouts referenced by those routes are part of that mounted
/// projection. Staged mutations intentionally update durable config only. An
/// unrelated hot-safe mutation must therefore never publish those staged fields
/// into `self.config` as a side effect.
///
/// Every other GatewayConfig field remains hot-publishable and comes from the
/// desired config. Protected routes are transactional as a collection once any
/// change crosses a gateway-subset boundary, which keeps staged renames from
/// half-publishing. Loadouts remain mergeable name-by-name: only values used by
/// enabled desired or runtime subset routes stay pinned to the runtime version.
pub(crate) fn runtime_config_for_desired(
    current: &GatewayConfig,
    desired: &GatewayConfig,
) -> GatewayConfig {
    let mut effective = desired.clone();
    effective.protected_mcp_routes = runtime_protected_routes(current, desired);
    effective.loadouts = runtime_loadouts(current, desired);
    effective
}

fn runtime_protected_routes(
    current: &GatewayConfig,
    desired: &GatewayConfig,
) -> Vec<ProtectedMcpRouteConfig> {
    // A staged gateway-subset change is one startup-router transaction. Freeze
    // the complete route collection until restart rather than trying to merge
    // entries by name: a rename makes the old runtime route and new desired
    // route look like unrelated remove/add rows, and a name-by-name merge would
    // otherwise hot-publish the new half of that staged rename.
    if protected_routes_have_restart_debt(current, desired) {
        return current.protected_mcp_routes.clone();
    }
    desired.protected_mcp_routes.clone()
}

pub(crate) fn protected_routes_have_restart_debt(
    current: &GatewayConfig,
    desired: &GatewayConfig,
) -> bool {
    for runtime_route in &current.protected_mcp_routes {
        match desired
            .protected_mcp_routes
            .iter()
            .find(|route| route.name == runtime_route.name)
        {
            Some(desired_route) => {
                if desired_route != runtime_route
                    && (desired_route.is_gateway_subset() || runtime_route.is_gateway_subset())
                {
                    return true;
                }
            }
            None if runtime_route.is_gateway_subset() => return true,
            None => {}
        }
    }

    desired.protected_mcp_routes.iter().any(|desired_route| {
        desired_route.is_gateway_subset()
            && !current
                .protected_mcp_routes
                .iter()
                .any(|route| route.name == desired_route.name)
    })
}

fn runtime_loadouts(current: &GatewayConfig, desired: &GatewayConfig) -> Vec<GatewayLoadoutConfig> {
    let mut effective = Vec::with_capacity(desired.loadouts.len().max(current.loadouts.len()));

    for desired_loadout in &desired.loadouts {
        let runtime_loadout = current
            .loadouts
            .iter()
            .find(|loadout| loadout.name == desired_loadout.name);
        let restart_bound = runtime_loadout != Some(desired_loadout)
            && (loadout_has_enabled_route(desired, &desired_loadout.name)
                || loadout_has_enabled_route(current, &desired_loadout.name));
        if restart_bound {
            if let Some(runtime_loadout) = runtime_loadout {
                effective.push(runtime_loadout.clone());
            }
        } else {
            effective.push(desired_loadout.clone());
        }
    }

    for runtime_loadout in &current.loadouts {
        if desired
            .loadouts
            .iter()
            .any(|loadout| loadout.name == runtime_loadout.name)
        {
            continue;
        }
        if loadout_has_enabled_route(desired, &runtime_loadout.name)
            || loadout_has_enabled_route(current, &runtime_loadout.name)
        {
            effective.push(runtime_loadout.clone());
        }
    }

    effective
}

fn loadout_has_enabled_route(cfg: &GatewayConfig, loadout: &str) -> bool {
    cfg.protected_mcp_routes.iter().any(|route| {
        if !route.enabled {
            return false;
        }
        let Some(ProtectedMcpRouteTarget::GatewaySubset(target)) = route.target.as_ref() else {
            return false;
        };
        target.loadout.as_deref() == Some(loadout)
    })
}

impl GatewayManager {
    /// Cancellation-safe direct persistence for mutations that do not require
    /// an upstream pool reload. The owned task retains both mutation leases
    /// through durable write and in-memory publication.
    pub(crate) async fn persist_config_owned(
        &self,
        mutation_guard: ConfigMutationGuard,
        cfg: GatewayConfig,
    ) -> Result<(), ToolError> {
        let manager = self.clone();
        tokio::spawn(async move {
            let _mutation_guard = mutation_guard;
            manager.backup_config_before_persist().await?;
            manager.persist_config(cfg).await
        })
        .await
        .map_err(|error| {
            ToolError::internal_message(format!("gateway config persist task failed: {error}"))
        })?
    }

    /// Cancellation-safe persistence for desired config that must not be
    /// published into the running process yet. The owned task retains both
    /// mutation leases until the atomic file write has completed, which keeps
    /// staged restart mutations serialized even if the request future drops.
    pub(crate) async fn persist_desired_config_owned(
        &self,
        mutation_guard: ConfigMutationGuard,
        cfg: GatewayConfig,
    ) -> Result<(), ToolError> {
        let manager = self.clone();
        tokio::spawn(async move {
            let _mutation_guard = mutation_guard;
            manager.backup_config_before_persist().await?;
            manager.write_config_file(&cfg).await
        })
        .await
        .map_err(|error| {
            ToolError::internal_message(format!(
                "gateway desired config persist task failed: {error}"
            ))
        })?
    }

    /// Serialize a full read-modify-persist-reconcile transaction both within
    /// this manager and against other Labby processes targeting the same file.
    ///
    /// The wait is bounded by [`CONFIG_MUTATION_WAIT`]: a caller that cannot
    /// get the lease in time fails with `service_unavailable` instead of
    /// parking indefinitely behind a wedged holder.
    pub(crate) async fn acquire_config_mutation(&self) -> Result<ConfigMutationGuard, ToolError> {
        self.acquire_config_mutation_within(CONFIG_MUTATION_WAIT)
            .await
    }

    /// `acquire_config_mutation` with an explicit wait bound.
    pub(crate) async fn acquire_config_mutation_within(
        &self,
        wait: Duration,
    ) -> Result<ConfigMutationGuard, ToolError> {
        let started = Instant::now();
        match tokio::time::timeout(wait, self.acquire_config_mutation_unbounded(started)).await {
            Ok(result) => result,
            Err(_) => {
                tracing::warn!(
                    surface = "dispatch",
                    service = "gateway",
                    action = "gateway.config.mutation_lock",
                    event = "lock.timeout",
                    waited_ms = started.elapsed().as_millis(),
                    "gateway config mutation lock not acquired within the wait bound"
                );
                Err(mutation_lease_busy(wait))
            }
        }
    }

    async fn acquire_config_mutation_unbounded(
        &self,
        started: Instant,
    ) -> Result<ConfigMutationGuard, ToolError> {
        #[cfg(test)]
        test_gates::signal_mutation_wait(&self.path);
        let local = Arc::clone(&self.config_mutation).lock_owned().await;
        let path = mutation_lock_path(&self.path);
        let (ready_tx, ready_rx) = oneshot::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        tokio::task::spawn_blocking(move || hold_config_mutation_lock(path, ready_tx, release_rx));
        ready_rx.await.map_err(|_| {
            ToolError::internal_message("gateway mutation lock task ended before acquisition")
        })??;
        tracing::info!(
            surface = "dispatch",
            service = "gateway",
            action = "gateway.config.mutation_lock",
            event = "lock.acquired",
            elapsed_ms = started.elapsed().as_millis(),
            "gateway config mutation lock acquired"
        );
        Ok(ConfigMutationGuard {
            _local: local,
            release: Some(release_tx),
        })
    }

    /// Read the latest durable revision while the mutation guard is held.
    pub(crate) async fn load_config_for_mutation(&self) -> Result<GatewayConfig, ToolError> {
        let path = self.path.clone();
        let durable = tokio::task::spawn_blocking(move || {
            if !path.exists() {
                return Ok(None);
            }
            load_gateway_config(&path).map(Some)
        })
        .await
        .map_err(|error| {
            ToolError::internal_message(format!(
                "gateway config mutation read task failed: {error}"
            ))
        })??;
        Ok(match durable {
            Some(config) => config,
            None => self.config.read().await.clone(),
        })
    }

    /// Persist and reconcile a candidate as one observable commit. If
    /// reconciliation fails, restore and reconcile the prior durable revision
    /// before returning the original error.
    pub(super) async fn commit_config_and_reload(
        &self,
        mutation_guard: ConfigMutationGuard,
        previous: GatewayConfig,
        candidate: GatewayConfig,
        origin: Option<&str>,
        owner: Option<UpstreamRuntimeOwner>,
    ) -> Result<crate::gateway::types::GatewayCatalogDiff, ToolError> {
        self.commit_config_and_reload_with_credential(
            mutation_guard,
            previous,
            candidate,
            origin,
            owner,
            CredentialWrites::default(),
        )
        .await
    }

    pub(super) async fn commit_config_and_reload_with_credential(
        &self,
        mutation_guard: ConfigMutationGuard,
        previous: GatewayConfig,
        candidate: GatewayConfig,
        origin: Option<&str>,
        owner: Option<UpstreamRuntimeOwner>,
        credentials: CredentialWrites,
    ) -> Result<crate::gateway::types::GatewayCatalogDiff, ToolError> {
        let manager = self.clone();
        let origin = origin.map(str::to_owned);
        tokio::spawn(async move {
            // The owned guard deliberately lives inside the detached task. If
            // the request future is cancelled after persistence, this task
            // still finishes commit or rollback before another mutation can
            // acquire either the process-local or cross-process lease.
            let _mutation_guard = mutation_guard;
            manager
                .commit_config_and_reload_owned(previous, candidate, origin, owner, credentials)
                .await
        })
        .await
        .map_err(|error| {
            ToolError::internal_message(format!("gateway config transaction task failed: {error}"))
        })?
    }

    async fn commit_config_and_reload_owned(
        &self,
        previous: GatewayConfig,
        candidate: GatewayConfig,
        origin: Option<String>,
        owner: Option<UpstreamRuntimeOwner>,
        credentials: CredentialWrites,
    ) -> Result<crate::gateway::types::GatewayCatalogDiff, ToolError> {
        let previous_revision = config_revision(&previous)?;
        let candidate_revision = config_revision(&candidate)?;
        self.backup_config_before_commit(&previous_revision).await?;
        let credential = credentials.bearer.as_ref();
        let previous_token = match credential {
            Some((env_name, _)) => self.snapshot_gateway_bearer_token(env_name).await?,
            None => None,
        };
        let mut previous_raw = Vec::with_capacity(credentials.raw.len());
        for (env_name, _) in &credentials.raw {
            previous_raw.push(self.snapshot_gateway_bearer_token(env_name).await?);
        }
        let bearer_changed = credential.map_or_else(Vec::new, |(env_name, _)| {
            credential_changed_upstreams(&previous, &candidate, env_name, cfg!(windows))
        });
        let mut credentials_changed = bearer_changed.clone();
        for (env_name, _) in &credentials.raw {
            for name in credential_changed_upstreams(&previous, &candidate, env_name, cfg!(windows))
            {
                if !credentials_changed.contains(&name) {
                    credentials_changed.push(name);
                }
            }
        }
        // Persisted file bytes are not necessarily the winning authority:
        // normalized-equivalent bearer values and genuine process overrides
        // preserve durable tasks while forcing touched transports to reconnect.
        // Header references revoke conservatively: bearer equality alone cannot
        // prove their authority is unchanged.
        let pool = self.current_pool_sync();
        let mut credential_authority_changed =
            credential.map_or_else(Vec::new, |(updated_env_name, token_value)| {
                let file_value = super::persist::normalize_gateway_bearer_token(token_value);
                let path = self.store.env_path();
                previous
                    .upstream
                    .iter()
                    .filter(|old| bearer_changed.contains(&old.name))
                    .filter(|old| {
                        if header_credential_requires_task_revocation(
                            old,
                            updated_env_name,
                            cfg!(windows),
                        ) {
                            return true;
                        }
                        let token = old.bearer_token_env.as_deref().and_then(|env_name| {
                            crate::upstream::auth::configured_bearer_token_after_file_update(
                                env_name,
                                &path,
                                &file_value,
                            )
                        });
                        pool.as_ref().is_none_or(|pool| {
                            !pool.task_bearer_authority_matches_token(&old.name, token)
                        })
                    })
                    .map(|old| old.name.clone())
                    .collect::<Vec<_>>()
            });
        // Secret stdio env values carry no retained-task authority digest, so
        // any managed write to one revokes the tasks of upstreams that use it.
        for (env_name, _) in &credentials.raw {
            for old in previous.upstream.iter().filter(|old| {
                header_credential_requires_task_revocation(old, env_name, cfg!(windows))
            }) {
                if !credential_authority_changed.contains(&old.name) {
                    credential_authority_changed.push(old.name.clone());
                }
            }
        }
        // Durable task revocation precedes publishing either credentials or
        // configuration. Its pending intent fences registrations until reconcile.
        let task_revocations = previous
            .upstream
            .iter()
            .filter(|old| {
                credential_authority_changed.contains(&old.name)
                    || candidate
                        .upstream
                        .iter()
                        .find(|new| new.name == old.name)
                        .is_none_or(|new| {
                            crate::gateway::code_mode::catalog_cache::fingerprint(new)
                                != crate::gateway::code_mode::catalog_cache::fingerprint(old)
                        })
            })
            .map(|old| old.name.clone())
            .collect();
        if let Some(pool) = pool {
            pool.prepare_task_config_revocation(task_revocations)
                .await
                .map_err(ToolError::internal_message)?;
        }
        let commit_result: Result<crate::gateway::types::GatewayCatalogDiff, ToolError> = async {
            if let Some((env_name, token_value)) = credential {
                self.persist_gateway_bearer_token(env_name, token_value)
                    .await?;
            }
            for (env_name, value) in &credentials.raw {
                self.persist_gateway_secret_env_value(env_name, value)
                    .await?;
            }
            self.write_config_file(&candidate).await?;
            let diff = self
                .reload_with_credentials_changed(
                    origin.as_deref(),
                    owner.clone(),
                    &credentials_changed,
                )
                .await?;
            if let Some(pool) = self.current_pool_sync() {
                pool.complete_task_config_revocation()
                    .await
                    .map_err(ToolError::internal_message)?;
            }
            Ok(diff)
        }
        .await;
        match commit_result {
            Ok(diff) => {
                tracing::info!(
                    surface = "dispatch",
                    service = "gateway",
                    action = "gateway.config.commit",
                    event = "commit.finish",
                    persisted_revision = candidate_revision,
                    live_revision = candidate_revision,
                    rollback = false,
                    "gateway config transaction committed"
                );
                Ok(diff)
            }
            Err(commit_error) => {
                tracing::warn!(
                    surface = "dispatch",
                    service = "gateway",
                    action = "gateway.config.commit",
                    event = "rollback.start",
                    persisted_revision = candidate_revision,
                    live_revision = previous_revision,
                    kind = commit_error.kind(),
                    rollback_outcome = "pending",
                    "gateway config reconcile failed; rolling back"
                );
                // Restore only this credential key, preserving unrelated host
                // writes, before rebuilding any peer from the prior config.
                if let Some((env_name, _)) = credential
                    && let Err(rollback_error) = self
                        .store
                        .restore_gateway_bearer_token(env_name, previous_token.as_deref())
                        .await
                {
                    return Err(ToolError::internal_message(format!(
                        "gateway reconcile failed ({commit_error}); credential rollback failed ({rollback_error})"
                    )));
                }
                for ((env_name, _), previous_value) in
                    credentials.raw.iter().zip(&previous_raw).rev()
                {
                    if let Err(rollback_error) = self
                        .store
                        .restore_gateway_bearer_token(env_name, previous_value.as_deref())
                        .await
                    {
                        return Err(ToolError::internal_message(format!(
                            "gateway reconcile failed ({commit_error}); credential rollback failed ({rollback_error})"
                        )));
                    }
                }
                if let Err(rollback_error) = self.roll_back_config_file(&previous).await {
                    tracing::error!(
                        surface = "dispatch",
                        service = "gateway",
                        action = "gateway.config.commit",
                        event = "rollback.error",
                        phase = "persist",
                        kind = rollback_error.kind(),
                        persisted_revision = candidate_revision,
                        live_revision = previous_revision,
                        rollback_outcome = "failed",
                        "gateway config rollback persist failed"
                    );
                    return Err(ToolError::internal_message(format!(
                        "gateway reconcile failed ({commit_error}); rollback persist failed ({rollback_error})"
                    )));
                }
                if let Err(rollback_error) = self
                    .reload_with_credentials_changed(origin.as_deref(), owner, &credentials_changed)
                    .await
                {
                    tracing::error!(
                        surface = "dispatch",
                        service = "gateway",
                        action = "gateway.config.commit",
                        event = "rollback.error",
                        phase = "reload",
                        kind = rollback_error.kind(),
                        persisted_revision = previous_revision,
                        live_revision = candidate_revision,
                        rollback_outcome = "failed",
                        "gateway config rollback reload failed"
                    );
                    return Err(ToolError::internal_message(format!(
                        "gateway reconcile failed ({commit_error}); rollback reload failed ({rollback_error})"
                    )));
                }
                if let Some(pool) = self.current_pool_sync()
                    && let Err(rollback_error) = pool.complete_task_config_revocation().await
                {
                    tracing::error!(
                        surface = "dispatch",
                        service = "gateway",
                        action = "gateway.config.commit",
                        event = "rollback.error",
                        phase = "task_revocation",
                        rollback_outcome = "failed",
                        "gateway config rollback task revocation failed"
                    );
                    return Err(ToolError::internal_message(format!(
                        "gateway reconcile failed ({commit_error}); rollback task revocation failed ({rollback_error})"
                    )));
                }
                tracing::warn!(
                    surface = "dispatch",
                    service = "gateway",
                    action = "gateway.config.commit",
                    event = "rollback.finish",
                    persisted_revision = previous_revision,
                    live_revision = previous_revision,
                    rollback = true,
                    rollback_outcome = "restored",
                    "gateway config transaction rolled back"
                );
                Err(commit_error)
            }
        }
    }

    async fn backup_config_before_persist(&self) -> Result<(), ToolError> {
        let revision = config_revision(&*self.config.read().await)?;
        self.backup_config_before_commit(&revision).await
    }

    async fn backup_config_before_commit(&self, revision: &str) -> Result<(), ToolError> {
        let source = self.path.clone();
        let backup = tokio::task::spawn_blocking(move || write_config_backup(&source))
            .await
            .map_err(|error| {
                ToolError::internal_message(format!("gateway config backup task failed: {error}"))
            })??;
        if let Some(backup) = backup {
            tracing::info!(
                surface = "dispatch",
                service = "gateway",
                action = "gateway.config.commit",
                event = "backup.finish",
                persisted_revision = revision,
                backup_path = %backup.display(),
                "gateway config backup completed"
            );
        }
        Ok(())
    }
}

#[cfg(test)]
pub(crate) mod test_gates {
    use std::collections::HashMap;
    use std::path::{Path, PathBuf};
    use std::sync::{Mutex, OnceLock};
    use tokio::sync::oneshot;

    fn waits() -> &'static Mutex<HashMap<PathBuf, oneshot::Sender<()>>> {
        static WAITS: OnceLock<Mutex<HashMap<PathBuf, oneshot::Sender<()>>>> = OnceLock::new();
        WAITS.get_or_init(|| Mutex::new(HashMap::new()))
    }

    pub(crate) fn next_mutation_wait(path: &Path) -> oneshot::Receiver<()> {
        let (sender, receiver) = oneshot::channel();
        assert!(
            waits()
                .lock()
                .unwrap()
                .insert(path.to_path_buf(), sender)
                .is_none()
        );
        receiver
    }

    pub(super) fn signal_mutation_wait(path: &Path) {
        if let Some(sender) = waits().lock().unwrap().remove(path) {
            let _ = sender.send(());
        }
    }
}

/// Save the current file as a numbered recovery copy and apply the shared
/// retention. Returns `None` when there is no file to copy yet.
fn write_config_backup(source: &std::path::Path) -> Result<Option<std::path::PathBuf>, ToolError> {
    use labby_runtime::config_backup::{
        CONFIG_BACKUP_RETENTION, create_config_backup, prune_config_backups,
    };

    let failed = |error: std::io::Error| {
        ToolError::internal_message(format!(
            "failed to back up gateway config {}: {error}",
            source.display()
        ))
    };
    let contents = match std::fs::read(source) {
        Ok(contents) => contents,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(failed(error)),
    };
    let backup = create_config_backup(
        source,
        &contents,
        crate::gateway::config::set_file_permissions_600,
    )
    .map_err(failed)?;
    // The recovery copy exists, so leftover old copies must not stop the edit.
    if let Err(error) = prune_config_backups(source, CONFIG_BACKUP_RETENTION) {
        tracing::warn!(
            surface = "dispatch",
            service = "gateway",
            action = "gateway.config.commit",
            event = "backup.prune_failed",
            error = %error,
            "old config backups could not be removed"
        );
    }
    Ok(Some(backup))
}

fn config_revision(config: &GatewayConfig) -> Result<String, ToolError> {
    config_revision_with(config, toml::to_string)
}

fn config_revision_with<E>(
    config: &GatewayConfig,
    serialize: impl FnOnce(&GatewayConfig) -> Result<String, E>,
) -> Result<String, ToolError>
where
    E: std::fmt::Display,
{
    use sha2::{Digest as _, Sha256};

    let encoded = serialize(config).map_err(|error| {
        ToolError::internal_message(format!(
            "failed to serialize gateway config for transaction revision: {error}"
        ))
    })?;
    let digest = Sha256::digest(encoded.as_bytes());
    Ok(hex::encode(&digest[..8]))
}

#[cfg(test)]
mod config_revision_tests {
    use super::*;

    #[test]
    fn serialization_failure_is_not_hashed_as_an_empty_config() {
        let config = GatewayConfig::default();
        let error = config_revision_with(&config, |_| {
            Err::<String, _>("injected serialization failure")
        })
        .unwrap_err();

        assert!(
            error
                .to_string()
                .contains("failed to serialize gateway config for transaction revision")
        );
        assert!(error.to_string().contains("injected serialization failure"));
    }
}

/// Run `change` while holding the lease every gateway configuration mutation
/// takes for `config_path`, in this process and in others.
///
/// For host writers of gateway-owned `config.toml` keys outside
/// [`GatewayManager`]: without the lease, a mutation that read the file before
/// `change` and persists after it would write the old values back. Blocks the
/// calling thread, so async callers run it on a blocking worker.
///
/// # Errors
///
/// `service_unavailable` when another change keeps the lease past the wait
/// bound the manager uses itself; `change` has not run then.
pub fn with_config_mutation_lease<T>(
    config_path: &std::path::Path,
    change: impl FnOnce() -> T,
) -> Result<T, ToolError> {
    with_config_mutation_lease_within(config_path, CONFIG_MUTATION_WAIT, change)
}

fn with_config_mutation_lease_within<T>(
    config_path: &std::path::Path,
    wait: Duration,
    change: impl FnOnce() -> T,
) -> Result<T, ToolError> {
    let path = mutation_lock_path(config_path);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|error| {
            ToolError::internal_message(format!(
                "failed to create gateway mutation lock directory {}: {error}",
                parent.display()
            ))
        })?;
    }
    let mut lock = RwLock::new(open_config_mutation_lock(&path)?);
    let started = Instant::now();
    loop {
        match lock.try_write() {
            Ok(_guard) => return Ok(change()),
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {}
            Err(error) => {
                return Err(ToolError::internal_message(format!(
                    "failed to acquire gateway mutation lock {}: {error}",
                    path.display()
                )));
            }
        }
        if started.elapsed() >= wait {
            return Err(mutation_lease_busy(wait));
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn mutation_lease_busy(wait: Duration) -> ToolError {
    ToolError::Sdk {
        sdk_kind: "service_unavailable".to_owned(),
        message: format!(
            "gateway configuration is busy with another change; it was not released within {}s, retry once it finishes",
            wait.as_secs()
        ),
    }
}

// A blocking flock cannot be cancelled by dropping the async waiter. Poll the
// nonblocking operation so timed-out requests release their worker and file.
fn hold_config_mutation_lock(
    path: std::path::PathBuf,
    ready_tx: oneshot::Sender<Result<(), ToolError>>,
    release_rx: std::sync::mpsc::Receiver<()>,
) {
    let mut ready_tx = Some(ready_tx);
    let result = (|| {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|error| {
                ToolError::internal_message(format!(
                    "failed to create gateway mutation lock directory {}: {error}",
                    parent.display()
                ))
            })?;
        }
        let file = open_config_mutation_lock(&path)?;
        let mut lock = RwLock::new(file);
        loop {
            if ready_tx.as_ref().is_none_or(oneshot::Sender::is_closed) {
                return Ok(());
            }
            match lock.try_write() {
                Ok(_guard) => {
                    if ready_tx
                        .take()
                        .is_some_and(|sender| sender.send(Ok(())).is_ok())
                    {
                        let _ = release_rx.recv();
                    }
                    return Ok(());
                }
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {}
                Err(error) => {
                    return Err(ToolError::internal_message(format!(
                        "failed to acquire gateway mutation lock {}: {error}",
                        path.display()
                    )));
                }
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    })();
    if let (Err(error), Some(sender)) = (result, ready_tx.take()) {
        drop(sender.send(Err(error)));
    }
}

fn mutation_lock_path(path: &std::path::Path) -> std::path::PathBuf {
    let mut lock_path = path.to_path_buf();
    let name = path
        .file_name()
        .map(|name| format!("{}.mutation.lock", name.to_string_lossy()))
        .unwrap_or_else(|| "config.toml.mutation.lock".to_string());
    lock_path.set_file_name(name);
    lock_path
}

fn open_config_mutation_lock(path: &std::path::Path) -> Result<std::fs::File, ToolError> {
    labby_auth::util::open_restricted_lock_file(path).map_err(|error| {
        ToolError::internal_message(format!(
            "failed to open restricted gateway mutation lock {}: {error}",
            path.display()
        ))
    })
}

#[cfg(test)]
mod config_backup_tests {
    use super::*;

    #[test]
    fn a_missing_config_needs_no_backup() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("config.toml");
        assert!(write_config_backup(&source).unwrap().is_none());
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
    }

    #[test]
    fn old_copies_that_cannot_be_removed_do_not_block_the_backup() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("config.toml");
        std::fs::write(&source, "a = 1\n").unwrap();
        for index in 0..11 {
            std::fs::create_dir(dir.path().join(format!("config.toml.bak.{index:02}"))).unwrap();
        }
        let backup = write_config_backup(&source).unwrap().unwrap();
        assert_eq!(std::fs::read_to_string(backup).unwrap(), "a = 1\n");
    }

    #[test]
    fn an_unreadable_config_stops_the_edit() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("config.toml");
        std::fs::create_dir(&source).unwrap();
        let error = write_config_backup(&source).unwrap_err();
        assert!(error.to_string().contains("failed to back up"), "{error}");
    }
}

#[cfg(all(test, windows))]
mod windows_acl_tests {
    use super::*;

    #[test]
    fn backup_from_permissive_parent_has_private_acl_and_no_temp_residue() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("config.toml");
        std::fs::write(&source, "secret = 'value'\n").unwrap();
        let loosen = std::process::Command::new("icacls.exe")
            .arg(dir.path())
            .args(["/grant", "*S-1-1-0:(OI)(CI)(F)"])
            .status()
            .unwrap();
        assert!(loosen.success());

        let backup = write_config_backup(&source).unwrap().unwrap();
        crate::gateway::config::tests::assert_private_windows_acl(&backup);
        let leftovers = std::fs::read_dir(dir.path())
            .unwrap()
            .filter_map(Result::ok)
            .filter(|entry| entry.path() != source && entry.path() != backup)
            .count();
        assert_eq!(leftovers, 0, "backup temp file leaked");
    }
}

#[cfg(all(test, unix))]
mod mutation_lock_tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt as _;

    #[tokio::test]
    async fn cancelled_file_lock_wait_exits_while_holder_remains_locked() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml.mutation.lock");
        let mut holder = RwLock::new(open_config_mutation_lock(&path).unwrap());
        let _guard = holder.write().unwrap();
        let (ready_tx, mut ready_rx) = oneshot::channel();
        let (_release_tx, release_rx) = std::sync::mpsc::channel();
        let worker = tokio::task::spawn_blocking(move || {
            hold_config_mutation_lock(path, ready_tx, release_rx);
        });
        assert!(
            tokio::time::timeout(Duration::from_millis(30), &mut ready_rx)
                .await
                .is_err()
        );
        drop(ready_rx);
        tokio::time::timeout(Duration::from_secs(1), worker)
            .await
            .expect("cancelled waiter must exit before the holder releases")
            .unwrap();
    }

    #[test]
    fn host_change_waits_for_the_lease_and_never_runs_without_it() {
        let dir = tempfile::tempdir().unwrap();
        let config = dir.path().join("home").join("config.toml");
        // No holder: runs at once, also before the directory exists.
        assert_eq!(with_config_mutation_lease(&config, || 7).unwrap(), 7);

        let mut holder =
            RwLock::new(open_config_mutation_lock(&mutation_lock_path(&config)).unwrap());
        let held = holder.write().unwrap();
        let mut ran = false;
        let error = with_config_mutation_lease_within(&config, Duration::from_millis(50), || {
            ran = true;
        })
        .unwrap_err();
        assert_eq!(error.kind(), "service_unavailable");
        assert!(!ran);

        let waiting = {
            let config = config.clone();
            std::thread::spawn(move || with_config_mutation_lease(&config, Instant::now).unwrap())
        };
        std::thread::sleep(Duration::from_millis(100));
        let released = Instant::now();
        drop(held);
        assert!(waiting.join().unwrap() >= released);
    }

    #[test]
    fn mutation_lock_is_restricted_before_use() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml.mutation.lock");
        let file = open_config_mutation_lock(&path).unwrap();
        assert_eq!(file.metadata().unwrap().permissions().mode() & 0o777, 0o600);
    }
}

#[cfg(test)]
mod credential_name_tests {
    use super::*;

    #[test]
    fn shared_header_credential_writes_require_task_revocation_without_bearer_changes() {
        let header_only: labby_runtime::gateway_config::UpstreamConfig =
            serde_json::from_value(serde_json::json!({
                "name":"header-only", "url":"https://fixture.invalid/mcp",
                "headers_env":{"x-secret":"CF_SECRET"}
            }))
            .unwrap();
        assert!(header_only.bearer_token_env.is_none());
        assert!(header_credential_requires_task_revocation(
            &header_only,
            "CF_SECRET",
            false
        ));
        assert!(!header_credential_requires_task_revocation(
            &header_only,
            "cf_secret",
            false
        ));
        assert!(header_credential_requires_task_revocation(
            &header_only,
            "cf_secret",
            true
        ));
        assert!(!header_credential_requires_task_revocation(
            &header_only,
            "UNRELATED",
            false
        ));
        let with_bearer: labby_runtime::gateway_config::UpstreamConfig =
            serde_json::from_value(serde_json::json!({
                "name":"separate-bearer", "url":"https://fixture.invalid/mcp",
                "bearer_token_env":"UNCHANGED_BEARER",
                "headers_env":{"x-secret":"CF_SECRET"}
            }))
            .unwrap();
        assert!(header_credential_requires_task_revocation(
            &with_bearer,
            "CF_SECRET",
            false
        ));
        assert!(!header_credential_requires_task_revocation(
            &with_bearer,
            "UNCHANGED_BEARER",
            false
        ));
    }

    #[test]
    fn credential_reload_includes_header_references_in_prior_and_candidate_configs() {
        let candidate: GatewayConfig = serde_json::from_value(serde_json::json!({"upstream":[
            {"name":"bearer","url":"https://fixture.invalid/mcp","bearer_token_env":"CF_SECRET"},
            {"name":"header","url":"https://fixture.invalid/mcp","headers_env":{"CF-Access-Client-Secret":"CF_SECRET"}},
            {"name":"alias","url":"https://fixture.invalid/mcp","headers_env":{"x-secret":"cf_secret"}},
            {"name":"other","url":"https://fixture.invalid/mcp","headers_env":{"x-secret":"OTHER_SECRET"}}
        ]})).unwrap();
        let previous: GatewayConfig = serde_json::from_value(serde_json::json!({"upstream":[
            {"name":"removed","url":"https://fixture.invalid/mcp","headers_env":{"x-secret":"CF_SECRET"}}
        ]})).unwrap();
        assert_eq!(
            credential_changed_upstreams(&previous, &candidate, "CF_SECRET", false),
            vec!["bearer", "header", "removed"],
        );
        assert_eq!(
            credential_changed_upstreams(&previous, &candidate, "CF_SECRET", true),
            vec!["bearer", "header", "alias", "removed"],
        );
    }

    #[test]
    fn credential_reload_marks_all_windows_alias_upstreams_changed() {
        let candidate: GatewayConfig = serde_json::from_value(serde_json::json!({"upstream":[
            {"name":"selected","url":"https://fixture.invalid/mcp","bearer_token_env":"LABBY_TOKEN"},
            {"name":"sibling","url":"https://fixture.invalid/mcp","bearer_token_env":"Labby_Token"},
            {"name":"unrelated","url":"https://fixture.invalid/mcp","bearer_token_env":"OTHER_TOKEN"}
        ]})).unwrap();
        let previous: GatewayConfig = serde_json::from_value(serde_json::json!({"upstream":[
            {"name":"removed-alias","url":"https://fixture.invalid/mcp","bearer_token_env":"labby_token"}
        ]})).unwrap();
        assert_eq!(
            credential_changed_upstreams(&previous, &candidate, "LABBY_TOKEN", true),
            vec!["selected", "sibling", "removed-alias"],
            "new, sibling, and prior aliases must rebuild peers after a Windows credential change"
        );
        assert_eq!(
            credential_changed_upstreams(&previous, &candidate, "LABBY_TOKEN", false),
            vec!["selected"],
            "Unix credential changes remain case-sensitive"
        );
    }
}

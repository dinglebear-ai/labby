//! Host-owned [`GatewayConfigStore`] implementation for `lab`.
//!
//! `labby-gateway` owns the in-memory [`GatewayConfig`] and all runtime behavior,
//! but it must not own the host's full [`LabConfig`], the `config.toml` render
//! path (with its foreign-key-preservation invariant), or the `.env` credential
//! helpers — those are shared with non-gateway Labby code and stay here.
//!
//! [`LabConfigStore`] is injected into `GatewayManager` at construction. It
//! holds the live `Arc<RwLock<LabConfig>>`, writes the gateway-owned sections
//! back into it on `persist`, and edits the changed settings into the existing
//! `config.toml` (`write_locked`), which preserves everything else in the file
//! byte-for-byte. Env writes go through the host's
//! canonical [`crate::config::env_merge`] backup-first / atomic merge
//! primitive (via [`crate::config::write_service_creds`]) and refresh any
//! cached service clients.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError, RwLock};

use labby_gateway::gateway::config_store::{GatewayConfigStore, StoreFuture};
use labby_runtime::gateway_config::{GatewayConfig, ResolvedPublicUrls};

use crate::config::{EnvCredential, LabConfig};
use crate::dispatch::clients::SharedServiceClients;
use crate::dispatch::error::ToolError;

// `load_gateway_config` is consumed by the gateway API integration tests.
// Allow the bin-target unused-import lint for the test-only re-export.
#[allow(unused_imports)]
pub use host_config::load_gateway_config;
#[cfg(test)]
pub(crate) use host_config::write_gateway_config;

/// Host-owned [`GatewayConfigStore`] backed by the live [`LabConfig`].
pub struct LabConfigStore {
    /// Live config the manager's gateway sections are persisted back into.
    config: Arc<RwLock<LabConfig>>,
    /// Path to the owned `config.toml`.
    config_path: PathBuf,
    /// Cached service clients to refresh after a credential write.
    service_clients: Option<SharedServiceClients>,
    /// The file text the last persist replaced and wrote, for a rollback.
    last_edit: Mutex<Option<ConfigEdit>>,
}

struct ConfigEdit {
    before: String,
    after: String,
}

impl LabConfigStore {
    /// Build a store over the live `config` and the owned `config_path`.
    #[must_use]
    pub fn new(config: Arc<RwLock<LabConfig>>, config_path: PathBuf) -> Self {
        Self {
            config,
            config_path,
            service_clients: None,
            last_edit: Mutex::new(None),
        }
    }

    /// Attach cached service clients to refresh after credential writes.
    #[must_use]
    pub fn with_service_clients(mut self, clients: SharedServiceClients) -> Self {
        self.service_clients = Some(clients);
        self
    }

    fn resolved_env_path(&self) -> PathBuf {
        // Configuration and credentials belong to the same selected installation.
        self.config_path.with_file_name(".env")
    }

    /// Backup-first atomic write of `creds` via the canonical
    /// [`crate::config::env_merge`] merge primitive, then refresh cached
    /// clients if anything actually changed.
    async fn write_creds_and_refresh(&self, creds: Vec<EnvCredential>) -> Result<(), ToolError> {
        if creds.is_empty() {
            return Ok(());
        }
        let env_path = self.resolved_env_path();
        let env_path_for_write = env_path.clone();
        let written_keys: Vec<String> = creds.iter().map(|cred| cred.env_field.clone()).collect();
        let outcome = tokio::task::spawn_blocking(move || {
            crate::config::write_service_creds(&env_path_for_write, &creds, true)
        })
        .await
        .map_err(|e| ToolError::internal_message(format!("env write task failed: {e}")))?
        .map_err(|e| ToolError::internal_message(format!("failed to write env file: {e}")))?;
        crate::config::watch::acknowledge_managed_env_write(&env_path, written_keys);

        // merge() is idempotent — `written == 0` means every requested key
        // already matched, so there is nothing for cached clients to pick up.
        if outcome.written == 0 {
            return Ok(());
        }

        if let Some(service_clients) = &self.service_clients {
            service_clients
                .refresh_from_env_path(&env_path)
                .await
                .map_err(|e| {
                    ToolError::internal_message(format!(
                        "failed to refresh service clients from {}: {e}",
                        env_path.display()
                    ))
                })?;
        }
        Ok(())
    }
}

impl GatewayConfigStore for LabConfigStore {
    fn public_urls(&self) -> ResolvedPublicUrls {
        // Read the live LabConfig synchronously. `public_urls` reads `auth`,
        // `public_urls`, and env vars the gateway does not model.
        match self.config.read() {
            Ok(guard) => guard.public_urls(),
            Err(poisoned) => poisoned.into_inner().public_urls(),
        }
    }

    fn set_process_code_mode_enabled(&self, enabled: bool) {
        crate::config::set_process_code_mode_enabled(enabled);
    }

    fn env_path(&self) -> PathBuf {
        self.resolved_env_path()
    }

    fn config_applied(&self, path: &std::path::Path, applied: Option<&str>) {
        // Same full parse and validation as startup, so a file whose gateway
        // slice reloads but whose other sections are invalid is never saved.
        // Save the exact text that applied when there is one, never a newer
        // save that has not been reconciled yet.
        let saved = match applied {
            Some(raw) => crate::config::remember_last_good_text(path, raw),
            None => crate::config::remember_last_good_config(path),
        };
        if let Err(error) = saved {
            tracing::warn!(
                surface = "cli",
                action = "config.last_good",
                error = %format!("{error:#}"),
                "config.toml was not saved as config.toml.last-good"
            );
        }
    }

    fn persist(&self, cfg: &GatewayConfig) -> Result<(), ToolError> {
        // Reload the latest full LabConfig under the write lock before applying
        // gateway-owned sections. Other Labby surfaces may have updated known
        // non-gateway config sections on disk after this store was constructed;
        // persisting gateway state must not overwrite those newer values with a
        // stale in-memory snapshot.
        let host_lock = crate::config::host_write::HostConfigLock::acquire(&self.config_path)
            .map_err(host_config::host_error)?;
        let mut guard = self
            .config
            .write()
            .unwrap_or_else(PoisonError::into_inner);
        let before = host_lock.read_raw().map_err(host_config::host_error)?;
        let mut snapshot = host_config::parse(&before)?;
        snapshot.apply_gateway_config(cfg);
        let after = host_config::write_locked(&host_lock, &snapshot)?;

        *guard = snapshot;
        *self
            .last_edit
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some(ConfigEdit { before, after });
        Ok(())
    }

    fn roll_back(&self, previous: &GatewayConfig) -> Result<(), ToolError> {
        let last_edit = self
            .last_edit
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        if let Some(edit) = last_edit {
            let host_lock = crate::config::host_write::HostConfigLock::acquire(&self.config_path)
                .map_err(host_config::host_error)?;
            let mut guard = self.config.write().unwrap_or_else(PoisonError::into_inner);
            let restored = host_config::parse(&edit.before)?;
            // A save made since the edit, or before the transaction began,
            // is not this rollback's to undo.
            let unchanged = host_lock.read_raw().map_err(host_config::host_error)? == edit.after;
            // A blank file beside a last good copy would read as a failed save.
            if unchanged
                && !edit.before.trim().is_empty()
                && toml::to_string(&restored.to_gateway_config()).ok()
                    == toml::to_string(previous).ok()
            {
                host_lock
                    .write(&edit.before)
                    .map_err(host_config::host_error)?;
                *guard = restored;
                return Ok(());
            }
        }
        self.persist(previous)
    }

    fn persist_gateway_bearer_token<'a>(
        &'a self,
        env_name: &'a str,
        token_value: &'a str,
    ) -> StoreFuture<'a, Result<(), ToolError>> {
        // Canonicalize this key only, including exported/duplicate entries.
        // The manager already validated the name and normalized the header.
        self.restore_gateway_bearer_token(env_name, Some(token_value))
    }

    fn restore_gateway_bearer_token<'a>(
        &'a self,
        env_name: &'a str,
        previous: Option<&'a str>,
    ) -> StoreFuture<'a, Result<(), ToolError>> {
        Box::pin(async move {
            let env_path = self.resolved_env_path();
            let path = env_path.clone();
            let key = env_name.to_owned();
            let acknowledged = vec![key.clone()];
            let previous = previous.map(str::to_owned);
            let outcome = tokio::task::spawn_blocking(move || match previous.as_deref() {
                Some(value) => crate::config::env_merge::restore_key(&path, &key, Some(value)),
                None => crate::config::env_merge::remove_key(&path, &key),
            })
            .await
            .map_err(|_| ToolError::internal_message("credential rollback task failed"))?
            .map_err(|_| ToolError::internal_message("credential rollback failed"))?;
            crate::config::watch::acknowledge_managed_env_write(&env_path, acknowledged);
            if outcome.written != 0
                && let Some(clients) = &self.service_clients
            {
                clients
                    .refresh_from_env_path(&env_path)
                    .await
                    .map_err(|_| {
                        ToolError::internal_message("credential rollback client refresh failed")
                    })?;
            }
            Ok(())
        })
    }

    fn persist_service_env<'a>(
        &'a self,
        service: &'a str,
        values: &'a BTreeMap<String, String>,
    ) -> StoreFuture<'a, Result<(), ToolError>> {
        Box::pin(async move {
            let creds = values_to_service_creds(service, values);
            self.write_creds_and_refresh(creds).await
        })
    }
}

/// Map a service's `{FIELD: value}` set to host [`EnvCredential`]s. A
/// `{SERVICE}_URL` field is treated as the service URL; everything else is a
/// secret credential.
fn values_to_service_creds(service: &str, values: &BTreeMap<String, String>) -> Vec<EnvCredential> {
    let url_field = format!("{}_URL", service.to_uppercase());
    values
        .iter()
        .map(|(field, value)| {
            let url = (field == &url_field).then(|| value.clone());
            let secret = if url.is_some() {
                None
            } else {
                Some(value.clone())
            };
            EnvCredential {
                service: service.to_string(),
                url,
                secret,
                env_field: field.clone(),
            }
        })
        .collect()
}

// Used by `#[cfg(test)]` unit tests only.
#[cfg(test)]
static NEXT_TEST_GATEWAY_CONFIG_ID: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(0);

#[cfg(test)]
fn isolated_test_config_path(path: PathBuf) -> PathBuf {
    if path != *"config.toml" {
        return path;
    }

    let id = NEXT_TEST_GATEWAY_CONFIG_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    std::env::temp_dir().join(format!(
        "labby-test-gateway-config-{}-{id}.toml",
        std::process::id()
    ))
}

/// [`LabConfigStore`] with the process-wide Code Mode side effect suppressed.
///
/// `set_process_code_mode_enabled` writes a process-global atomic. Test
/// managers reload config freely and concurrently, so letting them drive that
/// global made them clobber whatever a `process_code_mode_test_guard` holder
/// had just set — `cargo test` runs these in parallel, and the guard's mutex
/// only serializes tests that take it, not managers reloading config. The
/// gateway crate's own test stores already no-op this hook
/// (`labby_gateway::gateway::config_store`); this keeps the host's test manager
/// consistent with them. Every other method delegates to the real store, so
/// persistence and credential behavior stay under test.
#[cfg(test)]
struct ProcessCodeModeInertStore(LabConfigStore);

#[cfg(test)]
impl GatewayConfigStore for ProcessCodeModeInertStore {
    fn public_urls(&self) -> ResolvedPublicUrls {
        self.0.public_urls()
    }

    fn set_process_code_mode_enabled(&self, _enabled: bool) {}

    fn env_path(&self) -> PathBuf {
        self.0.env_path()
    }

    fn persist(&self, cfg: &GatewayConfig) -> Result<(), ToolError> {
        self.0.persist(cfg)
    }

    fn roll_back(&self, previous: &GatewayConfig) -> Result<(), ToolError> {
        self.0.roll_back(previous)
    }

    fn persist_gateway_bearer_token<'a>(
        &'a self,
        env_name: &'a str,
        token_value: &'a str,
    ) -> StoreFuture<'a, Result<(), ToolError>> {
        self.0.persist_gateway_bearer_token(env_name, token_value)
    }

    fn restore_gateway_bearer_token<'a>(
        &'a self,
        env_name: &'a str,
        previous: Option<&'a str>,
    ) -> StoreFuture<'a, Result<(), ToolError>> {
        self.0.restore_gateway_bearer_token(env_name, previous)
    }

    fn persist_service_env<'a>(
        &'a self,
        service: &'a str,
        values: &'a BTreeMap<String, String>,
    ) -> StoreFuture<'a, Result<(), ToolError>> {
        self.0.persist_service_env(service, values)
    }
}

#[cfg(test)]
pub(crate) fn test_gateway_manager(
    path: PathBuf,
    runtime: labby_gateway::gateway::manager::GatewayRuntimeHandle,
) -> labby_gateway::gateway::manager::GatewayManager {
    let path = isolated_test_config_path(path);
    let config = Arc::new(RwLock::new(LabConfig::default()));
    let store = Arc::new(ProcessCodeModeInertStore(LabConfigStore::new(
        config,
        path.clone(),
    )));
    // Mirror production wiring so the Code Mode `labby` namespace is served.
    labby_gateway::gateway::manager::GatewayManager::with_store(path, runtime, store)
        .with_code_mode_native_provider(Arc::new(
            crate::mcp::codemode_native::CanonicalNativeProvider,
        ))
}

/// Host-owned `config.toml` render path: edit only the gateway settings that
/// changed, so comments, unset defaults and every other section survive.
mod host_config {
    use std::path::Path;

    use crate::config::host_write::{HostConfigLock, HostWriteError};

    use crate::config::{GATEWAY_OWNED_KEYS, LabConfig};
    use crate::dispatch::error::ToolError;

    pub(super) fn host_error(error: HostWriteError) -> ToolError {
        ToolError::Sdk {
            sdk_kind: match error {
                HostWriteError::Busy => "configuration_busy",
                HostWriteError::Durability => "durability_uncertain",
                _ => "configuration_io_error",
            }
            .into(),
            message: error.to_string(),
        }
    }

    /// Load the gateway-relevant config from `path` as a full [`LabConfig`].
    ///
    /// Consumed by the gateway API integration tests (in the lib test target);
    /// allow dead_code so the bin-target build, which does not compile those
    /// tests, stays lint-clean.
    #[allow(dead_code)]
    pub fn load_gateway_config(path: &Path) -> Result<LabConfig, ToolError> {
        let lock = HostConfigLock::acquire(path).map_err(host_error)?;
        load_locked(&lock)
    }

    pub(super) fn load_locked(lock: &HostConfigLock) -> Result<LabConfig, ToolError> {
        parse(&lock.read_raw().map_err(host_error)?)
    }

    pub(super) fn parse(raw: &str) -> Result<LabConfig, ToolError> {
        if let Some(problem) = labby_runtime::gateway_config::unsupported_config_version(raw) {
            return Err(ToolError::Sdk {
                sdk_kind: "invalid_configuration".into(),
                message: format!("{problem}; nothing was changed"),
            });
        }
        let mut cfg: LabConfig =
            toml::from_str(raw).map_err(|_| host_error(HostWriteError::InvalidDocument))?;
        cfg.normalize_protected_mcp_routes()
            .map_err(|_| host_error(HostWriteError::InvalidDocument))?;
        Ok(cfg)
    }

    #[cfg(test)]
    pub(crate) fn write_gateway_config(path: &Path, cfg: &LabConfig) -> Result<(), ToolError> {
        let lock = HostConfigLock::acquire(path).map_err(host_error)?;
        write_locked(&lock, cfg).map(drop)
    }

    /// Edit `cfg`'s changed gateway settings into the existing document and
    /// atomically replace the locked file. Returns the text written.
    pub(super) fn write_locked(
        lock: &HostConfigLock,
        cfg: &LabConfig,
    ) -> Result<String, ToolError> {
        cfg.validate().map_err(|_| ToolError::Sdk {
            sdk_kind: "invalid_configuration".into(),
            message: "invalid gateway configuration".into(),
        })?;
        let raw = lock.read_raw().map_err(host_error)?;
        let owned_keys: Vec<&str> = std::iter::once("config_version")
            .chain(GATEWAY_OWNED_KEYS.iter().copied())
            .collect();
        let rendered = labby_gateway::gateway::config_render::render_owned_config(
            &raw,
            cfg,
            &owned_keys,
            &["config_version"],
            |raw| parse(raw).map_err(|error| anyhow::anyhow!("{error}")),
        )
        .map_err(|_| host_error(HostWriteError::InvalidDocument))?;
        lock.write(&rendered).map_err(host_error)?;
        Ok(rendered)
    }
}

#[cfg(test)]
#[path = "config_store_version_tests.rs"]
mod version_tests;

#[cfg(test)]
mod tests {

    #[tokio::test]
    async fn bearer_compensation_preserves_current_unrelated_keys() {
        let dir = tempfile::tempdir().unwrap();
        let store = LabConfigStore::new(
            Arc::new(RwLock::new(LabConfig::default())),
            dir.path().join("config.toml"),
        );
        let env_path = store.env_path();
        std::fs::write(
            &env_path,
            "# operator note\nexport\tTOKEN=replacement\nTOKEN=duplicate\nUNRELATED_NEW=survives\n",
        )
        .unwrap();
        store
            .persist_gateway_bearer_token("TOKEN", "Bearer saved")
            .await
            .unwrap();
        let first = dotenvy::from_path_iter(&env_path)
            .unwrap()
            .map(Result::unwrap)
            .find(|(key, _)| key == "TOKEN")
            .unwrap()
            .1;
        assert_eq!(first, "Bearer saved");
        store
            .restore_gateway_bearer_token("TOKEN", Some("previous"))
            .await
            .unwrap();
        let values: BTreeMap<_, _> = dotenvy::from_path_iter(&env_path)
            .unwrap()
            .map(Result::unwrap)
            .collect();
        assert_eq!(values.get("TOKEN").map(String::as_str), Some("previous"));
        assert_eq!(
            values.get("UNRELATED_NEW").map(String::as_str),
            Some("survives")
        );
        store
            .restore_gateway_bearer_token("TOKEN", None)
            .await
            .unwrap();
        assert_eq!(
            std::fs::read_to_string(&env_path).unwrap(),
            "# operator note\nUNRELATED_NEW=survives\n"
        );
        let backup = std::fs::read_dir(dir.path())
            .unwrap()
            .filter_map(Result::ok)
            .find(|entry| entry.file_name().to_string_lossy().starts_with(".env.bak."))
            .unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            assert_eq!(
                backup.metadata().unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
        #[cfg(not(unix))]
        assert!(backup.metadata().unwrap().is_file());
    }

    #[test]
    fn credentials_follow_the_selected_config_installation() {
        let dir = tempfile::tempdir().unwrap();
        let store = LabConfigStore::new(
            Arc::new(RwLock::new(LabConfig::default())),
            dir.path().join("installation-a/config.toml"),
        );
        assert_eq!(
            store.resolved_env_path(),
            dir.path().join("installation-a/.env")
        );
    }

    use super::*;

    #[test]
    fn legacy_relative_test_config_paths_are_isolated() {
        let first = isolated_test_config_path(PathBuf::from("config.toml"));
        let second = isolated_test_config_path(PathBuf::from("config.toml"));

        assert_ne!(first, second);
        assert_eq!(first.parent(), Some(std::env::temp_dir().as_path()));
        assert_eq!(second.parent(), Some(std::env::temp_dir().as_path()));
    }

    #[test]
    fn explicit_test_config_paths_are_preserved() {
        let explicit = std::env::temp_dir()
            .join("labby-explicit-test-config")
            .join("config.toml");

        assert_eq!(isolated_test_config_path(explicit.clone()), explicit);
    }

    /// Trust invariant: persisting a gateway mutation through the host store must
    /// preserve a FOREIGN top-level section (one `LabConfig` does not model),
    /// including its operator comment and formatting, byte-for-byte.
    ///
    /// `[deploy]`/`[device]` are intentionally NOT covered here: they are in
    /// `KNOWN_LAB_CONFIG_KEYS` and are rewritten from the struct by design.
    #[test]
    fn persist_preserves_foreign_top_level_section_byte_for_byte() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("config.toml");

        // A foreign section LabConfig does not model + a gateway section the
        // manager owns.
        let initial = "\
[experimental_external_tool]
# operator comment must survive
foo = 1

[gateway]

[[upstream]]
name = \"alpha\"
enabled = true
url = \"https://alpha.example.com/mcp\"
";
        std::fs::write(&path, initial).expect("write initial config");

        // Load the full LabConfig and seed the store with it.
        let loaded = load_gateway_config(&path).expect("load config");
        let store = LabConfigStore::new(Arc::new(RwLock::new(loaded.clone())), path.clone());

        // Mutate a gateway-owned upstream and persist through the host store.
        let mut gw = loaded.to_gateway_config();
        gw.upstream[0].enabled = false;
        store.persist(&gw).expect("persist gateway mutation");

        let rendered = std::fs::read_to_string(&path).expect("read persisted config");

        // The gateway mutation landed.
        let reloaded = load_gateway_config(&path).expect("reload config");
        assert!(
            !reloaded.upstream[0].enabled,
            "gateway upstream mutation must persist"
        );

        // The foreign section's comment + formatting survived byte-for-byte.
        assert!(
            rendered.contains("[experimental_external_tool]"),
            "foreign section header must survive, got:\n{rendered}"
        );
        assert!(
            rendered.contains("# operator comment must survive"),
            "foreign section operator comment must survive byte-for-byte, got:\n{rendered}"
        );
        assert!(
            rendered.contains("foo = 1"),
            "foreign section value must survive, got:\n{rendered}"
        );
    }

    #[test]
    fn persist_writes_only_the_changed_gateway_settings() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("config.toml");
        let initial = "\
# Operator header.

# Why alpha is off.
[[upstream]]
name = \"alpha\"
enabled = false # until Monday
url = \"https://alpha.example.com/mcp\"

[code_mode]
enabled = false # sized later
";
        std::fs::write(&path, initial).expect("write initial config");
        let loaded = load_gateway_config(&path).expect("load config");
        let store = LabConfigStore::new(Arc::new(RwLock::new(loaded.clone())), path.clone());

        let mut gw = loaded.to_gateway_config();
        gw.upstream[0].enabled = true;
        store.persist(&gw).expect("persist gateway mutation");

        let expected = initial
            .replace("enabled = false # until", "enabled = true # until")
            .replace("# Why alpha", "config_version = 1\n# Why alpha");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), expected);
    }

    #[test]
    fn rollback_returns_the_replaced_text_unless_the_file_changed_since() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("config.toml");
        let initial = "# Why alpha.\n[[upstream]]\nname = \"alpha\" # first\nurl = \"https://alpha.example.com/mcp\"\nfuture = 1\n\n[mcp]\nport = 8765\n";
        std::fs::write(&path, initial).expect("write initial config");
        let loaded = load_gateway_config(&path).expect("load config");
        let live = Arc::new(RwLock::new(loaded.clone()));
        let store = LabConfigStore::new(Arc::clone(&live), path.clone());
        let previous = loaded.to_gateway_config();
        let mut removed = previous.clone();
        removed.upstream.clear();

        store.persist(&removed).expect("persist");
        assert!(!std::fs::read_to_string(&path).unwrap().contains("alpha"));
        store.roll_back(&previous).expect("roll back");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), initial);
        assert_eq!(live.read().unwrap().upstream.len(), 1);

        store.persist(&removed).expect("persist again");
        let concurrent = std::fs::read_to_string(&path)
            .unwrap()
            .replace("8765", "9876");
        std::fs::write(&path, concurrent).unwrap();
        store.roll_back(&previous).expect("roll back past a save");
        let restored = std::fs::read_to_string(&path).unwrap();
        assert!(restored.contains("port = 9876"), "{restored}");
        assert!(restored.contains("name = \"alpha\""), "{restored}");
    }

    #[test]
    fn persist_preserves_known_non_gateway_disk_changes_after_store_creation() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("config.toml");
        let initial = "\
[api]
cors_origins = [\"https://old.example.com\"]

[gateway]

[[upstream]]
name = \"alpha\"
enabled = true
url = \"https://alpha.example.com/mcp\"
";
        std::fs::write(&path, initial).expect("write initial config");

        let loaded = load_gateway_config(&path).expect("load config");
        let store = LabConfigStore::new(Arc::new(RwLock::new(loaded.clone())), path.clone());

        let edited_on_disk = initial.replace("https://old.example.com", "https://new.example.com");
        std::fs::write(&path, edited_on_disk).expect("simulate separate config edit");

        let mut gw = loaded.to_gateway_config();
        gw.upstream[0].enabled = false;
        store.persist(&gw).expect("persist gateway mutation");

        let reloaded = load_gateway_config(&path).expect("reload config");
        assert!(
            !reloaded.upstream[0].enabled,
            "gateway upstream mutation must persist"
        );
        assert_eq!(
            reloaded.api.cors_origins,
            vec!["https://new.example.com"],
            "known non-gateway disk edits must survive gateway persistence"
        );
    }

    #[cfg(unix)]
    #[test]
    fn persist_restricts_host_config_permissions() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("config.toml");
        std::fs::write(&path, "[gateway]\n").expect("write initial config");
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644))
            .expect("loosen config permissions");

        let loaded = load_gateway_config(&path).expect("load config");
        let store = LabConfigStore::new(Arc::new(RwLock::new(loaded.clone())), path.clone());

        store
            .persist(&loaded.to_gateway_config())
            .expect("persist gateway config");

        let mode = std::fs::metadata(&path)
            .expect("config metadata")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600);
    }
}

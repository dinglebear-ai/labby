//! Server-to-server Skill acquisition terminating at the canonical import dispatch.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::{collections::BTreeMap, collections::BTreeSet, path::Path};

use labby_runtime::artifacts::{ArtifactAcquisition, ArtifactError};
use serde_json::Value;
use sha2::{Digest as _, Sha256};

use crate::access::AccessRuntime;

use super::audit::SkillLibraryCorrelationId;
use super::auth::SkillLibraryCaller;
use super::dispatch::{SkillLibraryDispatchError, SkillLibraryService};
use super::exact_source::ExactSourceConnection;
use super::params::SourceSelector;

const IMPORT_GATE_QUEUE_DEADLINE: std::time::Duration = std::time::Duration::from_secs(30);
const IMPORT_GATE_STRIPES: usize = 16;

pub(crate) type RepositoryFuture<'a> =
    Pin<Box<dyn Future<Output = Result<ArtifactAcquisition, ArtifactError>> + Send + 'a>>;

/// A configured server-side repository connection. Implementations own credentials and auth.
pub(crate) trait RepositoryConnection: Send + Sync {
    fn acquire_exact<'a>(
        &'a self,
        repository: &'a str,
        artifact_id: &'a str,
        object_id: &'a str,
    ) -> RepositoryFuture<'a>;
}

impl RepositoryConnection for ExactSourceConnection {
    fn acquire_exact<'a>(
        &'a self,
        repository: &'a str,
        artifact_id: &'a str,
        object_id: &'a str,
    ) -> RepositoryFuture<'a> {
        Box::pin(async move {
            if self.connection_id() != repository {
                return Err(ArtifactError::NotFound("import_connection"));
            }
            ExactSourceConnection::acquire_exact(self, artifact_id.to_owned(), object_id.to_owned())
                .await
        })
    }
}

/// One exact object on a server-configured repository connection.
#[derive(Clone)]
pub(crate) struct ImportSource {
    pub(crate) repository: String,
    pub(crate) artifact_id: String,
    pub(crate) object_id: String,
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum ImportAdapterError {
    #[error("requested import source is not configured")]
    SourceUnavailable,
    #[error(transparent)]
    Artifact(#[from] ArtifactError),
    #[error(transparent)]
    Dispatch(#[from] SkillLibraryDispatchError),
}

impl From<SourceSelector> for ImportSource {
    fn from(selector: SourceSelector) -> Self {
        let SourceSelector::Repository {
            connection_id,
            artifact_id,
            revision_id,
        } = selector;
        Self {
            repository: connection_id,
            artifact_id,
            object_id: revision_id,
        }
    }
}

/// Optional adapters plus bounded acquisition policy. Absence is local-only mode, not fallback.
pub(crate) struct ImportCoordinator {
    repository: BTreeMap<String, Arc<dyn RepositoryConnection>>,
    import_gates: [tokio::sync::Mutex<()>; IMPORT_GATE_STRIPES],
}

impl ImportCoordinator {
    fn import_gate_index(scope: &str) -> usize {
        let digest = Sha256::digest(scope.as_bytes());
        usize::from(digest[0]) % IMPORT_GATE_STRIPES
    }

    async fn acquire_import_gate(
        &self,
        scope: &str,
        deadline: std::time::Duration,
    ) -> Result<tokio::sync::MutexGuard<'_, ()>, ImportAdapterError> {
        tokio::time::timeout(
            deadline,
            self.import_gates[Self::import_gate_index(scope)].lock(),
        )
        .await
        .map_err(|_| ArtifactError::Busy.into())
    }

    fn request_digest(
        source: &ImportSource,
        expected_library_version: u64,
        idempotency_key: &str,
    ) -> Result<String, ArtifactError> {
        labby_runtime::artifacts::canonical_json::digest(&serde_json::json!({
            "action": "artifacts.import",
            "source": {
                "kind": "repository",
                "repository": source.repository,
                "artifact_id": source.artifact_id,
                "object_id": source.object_id,
            },
            "expected_library_version": expected_library_version,
            "idempotency_key": idempotency_key,
        }))
    }

    fn ensure_source_configured(&self, source: &ImportSource) -> Result<(), ImportAdapterError> {
        if self.repository.contains_key(&source.repository) {
            Ok(())
        } else {
            Err(ImportAdapterError::SourceUnavailable)
        }
    }

    /// Test convenience for the two steps the composition root runs.
    #[cfg(test)]
    pub(crate) fn from_host_config_with_env(
        config: &crate::config::LabConfig,
        staging_root: &Path,
        env: &impl Fn(&str) -> Option<std::ffi::OsString>,
    ) -> Result<Self, ArtifactError> {
        let sources = crate::dispatch::artifact_sources::admit_host_sources(config);
        sources.warn_rejections();
        Self::from_admitted_sources(&sources, staging_root, env)
    }

    /// Build exact-acquisition connections for every admitted source. A source
    /// whose credential is not provisioned yet is left unavailable.
    pub(crate) fn from_admitted_sources(
        sources: &crate::dispatch::artifact_sources::HostArtifactSources<'_>,
        staging_root: &Path,
        env: &impl Fn(&str) -> Option<std::ffi::OsString>,
    ) -> Result<Self, ArtifactError> {
        let mut imports = Self::empty();
        for admitted in &sources.admitted {
            match Self::connect_admitted(admitted, staging_root, env) {
                Ok(Some(connection)) => {
                    imports.insert_connection(admitted.source.id.clone(), connection);
                }
                Ok(None) => {}
                Err(error) => {
                    tracing::warn!(connection_id = %admitted.source.id, error = %error, "import source initialization failed; source disabled")
                }
            }
        }
        Ok(imports)
    }

    fn empty() -> Self {
        Self {
            repository: BTreeMap::new(),
            import_gates: std::array::from_fn(|_| tokio::sync::Mutex::new(())),
        }
    }

    fn insert_connection(&mut self, id: String, connection: ExactSourceConnection) {
        self.repository.insert(id, Arc::new(connection));
    }

    /// Build the acquisition connection for one admitted source. `Ok(None)`
    /// means the source's credential is not provisioned yet: the local library
    /// stays available and only this connection is unavailable, with the
    /// operator-visible reason logged here.
    fn connect_admitted(
        admitted: &crate::dispatch::artifact_sources::AdmittedArtifactSource<'_>,
        staging_root: &Path,
        env: &impl Fn(&str) -> Option<std::ffi::OsString>,
    ) -> Result<Option<ExactSourceConnection>, ArtifactError> {
        let source = admitted.source;
        let credential = match source.bearer_token_env.as_ref() {
            Some(name) => match env(name) {
                Some(secret) => {
                    let secret = secret
                        .into_string()
                        .map_err(|_| ArtifactError::InvalidField {
                            field: "source.bearer_token_env",
                            reason: "credential_not_utf8",
                        })?;
                    Some(
                        labby_runtime::artifacts::provider::ArtifactSourceCredential::bearer(
                            &secret,
                        )?,
                    )
                }
                None => {
                    tracing::warn!(
                        connection_id = %source.id,
                        env = %name,
                        "import source credential is not set; source disabled"
                    );
                    return Ok(None);
                }
            },
            None => None,
        };
        // The connection creates its staging directory only after its
        // transport validates, so a rejected source leaves no directory.
        let source_root = staging_root.join(&source.id);
        ExactSourceConnection::configured(
            source.id.clone(),
            admitted.endpoint.clone(),
            credential,
            source
                .pinned_addresses
                .iter()
                .copied()
                .collect::<BTreeSet<_>>(),
            admitted.endpoint_private_grants.clone(),
            source_root,
            Default::default(),
        )
        .map(Some)
    }

    /// Connection ids of every enabled import source, in id order.
    #[cfg(test)]
    pub(crate) fn connection_ids(&self) -> Vec<String> {
        self.repository.keys().cloned().collect()
    }

    #[cfg(test)]
    pub(crate) fn from_config(
        config: &crate::config::ArtifactPreferences,
        staging_root: &Path,
    ) -> Result<Self, ArtifactError> {
        Self::from_config_with_env(
            config,
            staging_root,
            &|name| std::env::var_os(name),
            &BTreeMap::new(),
        )
    }

    /// Strict test constructor: the first source the shared admission rejects
    /// fails construction, so unit tests can assert the exact rejection.
    #[cfg(test)]
    fn from_config_with_env(
        config: &crate::config::ArtifactPreferences,
        staging_root: &Path,
        env: &impl Fn(&str) -> Option<std::ffi::OsString>,
        private_hosts: &BTreeMap<String, BTreeSet<std::net::IpAddr>>,
    ) -> Result<Self, ArtifactError> {
        let sources = crate::dispatch::artifact_sources::admit_sources(config, private_hosts);
        if let Some(rejected) = sources.rejected.first() {
            return Err(rejected.to_artifact_error());
        }
        let mut imports = Self::empty();
        for admitted in &sources.admitted {
            if let Some(connection) = Self::connect_admitted(admitted, staging_root, env)? {
                imports.insert_connection(admitted.source.id.clone(), connection);
            }
        }
        Ok(imports)
    }

    #[cfg(test)]
    pub(crate) fn new(repository: Option<Arc<dyn RepositoryConnection>>) -> Self {
        Self {
            repository: repository
                .into_iter()
                .map(|connection| ("repo-1".to_owned(), connection))
                .collect(),
            ..Self::empty()
        }
    }

    async fn acquire(
        &self,
        source: ImportSource,
    ) -> Result<ArtifactAcquisition, ImportAdapterError> {
        let ImportSource {
            repository,
            artifact_id,
            object_id,
        } = source;
        validate_exact_repository_selector(&repository, &object_id)?;
        let acquisition = self
            .repository
            .get(&repository)
            .ok_or(ImportAdapterError::SourceUnavailable)?
            .acquire_exact(&repository, &artifact_id, &object_id)
            .await
            .map_err(ImportAdapterError::Artifact)?;
        if acquisition.interchange.provenance.provider.as_deref() != Some("repository")
            || acquisition.interchange.provenance.repository.as_deref() != Some(repository.as_str())
            || acquisition.interchange.provenance.reference.as_deref() != Some(object_id.as_str())
        {
            return Err(ArtifactError::Conflict("repository_exact_object_mismatch").into());
        }
        // This boundary also accepts independent repository providers. Validate
        // their payload before returning it to callers, off the async worker.
        tokio::task::spawn_blocking(move || {
            acquisition.validate()?;
            Ok(acquisition)
        })
        .await
        .map_err(|_| ArtifactError::Conflict("provider_validation_failed"))?
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn import<G: Send + Sync + 'static>(
        &self,
        service: &SkillLibraryService<G>,
        runtime: &AccessRuntime,
        caller: SkillLibraryCaller,
        project_id: &str,
        source: ImportSource,
        expected_library_version: u64,
        idempotency_key: String,
        correlation_id: &SkillLibraryCorrelationId,
    ) -> Result<Value, ImportAdapterError> {
        let request_digest =
            Self::request_digest(&source, expected_library_version, &idempotency_key)?;
        self.ensure_source_configured(&source)?;
        let _gate = self
            .acquire_import_gate(&request_digest, IMPORT_GATE_QUEUE_DEADLINE)
            .await?;
        if let Some(receipt) = service
            .replay_import(
                runtime,
                caller.clone(),
                project_id,
                &source.artifact_id,
                request_digest.clone(),
                &idempotency_key,
                correlation_id,
            )
            .await
            .map_err(ImportAdapterError::Dispatch)?
        {
            return Ok(receipt);
        }
        let acquisition = self.acquire(source).await?;
        service
            .import_acquired(
                runtime,
                caller,
                project_id,
                acquisition,
                request_digest,
                expected_library_version,
                idempotency_key,
                correlation_id,
            )
            .await
            .map_err(ImportAdapterError::Dispatch)
    }

    pub(crate) async fn acquire_selected_for_distribution(
        &self,
        source: SourceSelector,
    ) -> Result<ArtifactAcquisition, ImportAdapterError> {
        let source = ImportSource::from(source);
        self.ensure_source_configured(&source)?;
        self.acquire(source).await
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn import_selected<G: Send + Sync + 'static>(
        &self,
        service: &SkillLibraryService<G>,
        runtime: &AccessRuntime,
        caller: SkillLibraryCaller,
        project_id: &str,
        source: SourceSelector,
        expected_library_version: u64,
        idempotency_key: String,
        correlation_id: &SkillLibraryCorrelationId,
    ) -> Result<Value, ImportAdapterError> {
        self.import(
            service,
            runtime,
            caller,
            project_id,
            source.into(),
            expected_library_version,
            idempotency_key,
            correlation_id,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn import_batch_selected<G: Send + Sync + 'static>(
        &self,
        service: &SkillLibraryService<G>,
        runtime: &AccessRuntime,
        caller: SkillLibraryCaller,
        project_id: &str,
        sources: Vec<SourceSelector>,
        expected_library_version: u64,
        idempotency_key: String,
        correlation_id: &SkillLibraryCorrelationId,
    ) -> Result<Value, ImportAdapterError> {
        if sources.is_empty() || sources.len() > 100 {
            return Err(ArtifactError::InvalidField {
                field: "sources",
                reason: "batch_size",
            }
            .into());
        }
        super::params::validate_idempotency_key(&idempotency_key).map_err(|reason| {
            ArtifactError::InvalidField {
                field: "idempotency_key",
                reason,
            }
        })?;
        // Validate and derive every child key before the first provider call. Long but valid
        // parent keys use a deterministic digest so the derived key remains within the contract.
        let child_keys = (0..sources.len())
            .map(|index| derive_batch_idempotency_key(&idempotency_key, index))
            .collect::<Result<Vec<_>, _>>()?;

        let mut version = expected_library_version;
        let mut items = Vec::with_capacity(sources.len());
        for (index, (source, child_key)) in sources.into_iter().zip(child_keys).enumerate() {
            // Import and commit one item at a time. Reusing the single-item path keeps source
            // authorization, replay binding, single-flight acquisition and terminal auditing
            // identical for batch and individual requests without retaining acquired payloads.
            let value = match self
                .import(
                    service,
                    runtime,
                    caller.clone(),
                    project_id,
                    source.into(),
                    version,
                    child_key,
                    correlation_id,
                )
                .await
            {
                Ok(value) => value,
                Err(error) => {
                    return Ok(batch_partial_receipt(items, version, index, error));
                }
            };
            version = value
                .get("committed_library_version")
                .and_then(Value::as_u64)
                .ok_or(SkillLibraryDispatchError::Serialization)?;
            items.push(value);
        }
        Ok(serde_json::json!({
            "items": items,
            "imported": items.len(),
            "committed_library_version": version,
            "atomic": false
        }))
    }
}

fn derive_batch_idempotency_key(parent: &str, index: usize) -> Result<String, ImportAdapterError> {
    let direct = format!("{parent}:{index}");
    let key = if direct.len() <= super::params::MAX_IDEMPOTENCY_KEY_BYTES {
        direct
    } else {
        format!(
            "batch:{}:{index}",
            hex::encode(Sha256::digest(parent.as_bytes()))
        )
    };
    super::params::validate_idempotency_key(&key).map_err(|reason| {
        ImportAdapterError::Artifact(ArtifactError::InvalidField {
            field: "idempotency_key",
            reason,
        })
    })?;
    Ok(key)
}

fn batch_partial_receipt(
    items: Vec<Value>,
    committed_library_version: u64,
    failed_index: usize,
    error: ImportAdapterError,
) -> Value {
    let error = super::map_import_error(error);
    serde_json::json!({
        "imported": items.len(),
        "items": items,
        "failed_index": failed_index,
        "error": error,
        "committed_library_version": committed_library_version,
        "atomic": false
    })
}

fn validate_exact_repository_selector(
    repository: &str,
    object_id: &str,
) -> Result<(), ImportAdapterError> {
    let invalid = |value: &str| {
        value.is_empty()
            || value.len() > 512
            || value.chars().any(char::is_control)
            || value.contains('/')
            || value.contains('\\')
            || value.starts_with('-')
    };
    if invalid(repository) || invalid(object_id) || !object_id.starts_with("sha256:") {
        return Err(ArtifactError::InvalidField {
            field: "repository_object",
            reason: "exact_object_required",
        }
        .into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;
    use std::net::{IpAddr, Ipv4Addr};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    use labby_auth::{Authenticator, VerifiedIdentity};
    use labby_runtime::artifacts::provider::{
        ArtifactAcquisitionTransport, ArtifactFetchPolicy, ArtifactTransferGate,
        ArtifactTransportDeadlines, ArtifactTransportFuture, ExactArtifactProvider,
        ExactArtifactRequest,
    };
    use labby_runtime::artifacts::{
        ArtifactPayloadFile, ArtifactProvenance, LogicalSkillFile, materialize_logical_skill,
    };

    use super::*;
    use crate::access::{AccessStore, BootstrapOwnerInput};
    use crate::dispatch::skill_library::auth::SkillLibraryTransport;
    use crate::dispatch::skill_library::blocking::BoundedBlockingExecutor;
    use crate::dispatch::skill_library::dispatch::{
        ActivationCoordinator, ArtifactFirstPartyProjection, GenerationProjection,
    };
    use serde_json::json;

    #[test]
    fn host_sources_are_isolated_and_private_grants_remain_exact() {
        drop(rustls::crypto::ring::default_provider().install_default());
        let root = tempfile::tempdir().unwrap();
        let mut config: crate::config::LabConfig = toml::from_str(
            r#"
[[artifacts.sources]]
id = "private-repo"
kind = "repository"
endpoint = "https://repo.example.com/api/artifacts/exact"
pinned_addresses = ["10.1.0.8"]
[[artifacts.sources]]
id = "public-repo"
kind = "repository"
endpoint = "https://public.example.com/api/artifacts/exact"
pinned_addresses = ["8.8.8.8"]
"#,
        )
        .unwrap();
        let imports =
            ImportCoordinator::from_host_config_with_env(&config, root.path(), &|_| None).unwrap();
        assert!(!imports.repository.contains_key("private-repo"));
        assert!(imports.repository.contains_key("public-repo"));
        config.artifacts.private_hosts = Some(BTreeMap::from([(
            "repo.example.com".to_owned(),
            BTreeSet::from(["10.1.0.8".parse().unwrap()]),
        )]));
        let imports =
            ImportCoordinator::from_host_config_with_env(&config, root.path(), &|_| None).unwrap();
        assert!(imports.repository.contains_key("private-repo"));
        config.artifacts.sources[0].pinned_addresses = vec!["10.1.0.9".parse().unwrap()];
        let imports =
            ImportCoordinator::from_host_config_with_env(&config, root.path(), &|_| None).unwrap();
        assert!(!imports.repository.contains_key("private-repo"));
        assert!(imports.repository.contains_key("public-repo"));
        config.artifacts.sources[0].endpoint = "not a URL".to_owned();
        assert!(
            ImportCoordinator::from_host_config_with_env(&config, root.path(), &|_| None).is_ok()
        );
    }

    /// One exact skill as `repository` serves it: the provenance reference is
    /// the revision id.
    fn acquisition(name: &str, repository: &str) -> ArtifactAcquisition {
        let content = format!("---\nname: {name}\ndescription: imported\n---\nbody\n");
        let provenance = ArtifactProvenance {
            provider: Some("repository".to_owned()),
            repository: Some(repository.to_owned()),
            reference: Some(format!("sha256:{}", "0".repeat(64))),
            ..ArtifactProvenance::default()
        };
        let materialized = materialize_logical_skill(
            name,
            vec![LogicalSkillFile::new("SKILL.md", content.clone())],
            provenance,
        )
        .unwrap();
        let mut acquisition = ArtifactAcquisition {
            interchange: materialized.interchange,
            files: vec![ArtifactPayloadFile {
                path: "SKILL.md".to_owned(),
                bytes: content.into_bytes(),
            }],
        };
        acquisition.interchange.provenance.reference =
            Some(acquisition.interchange.revision.id.clone());
        acquisition.validate().unwrap();
        acquisition
    }

    #[test]
    fn batch_partial_receipt_preserves_indeterminate_recovery() {
        let receipt = batch_partial_receipt(
            vec![serde_json::json!({"committed_library_version": 7})],
            7,
            1,
            SkillLibraryDispatchError::BlockingIndeterminate {
                operation: "commit",
            }
            .into(),
        );
        assert_eq!(receipt["imported"], 1);
        assert_eq!(receipt["failed_index"], 1);
        assert_eq!(
            receipt["error"],
            serde_json::to_value(super::super::map_import_error(
                SkillLibraryDispatchError::BlockingIndeterminate {
                    operation: "commit"
                }
                .into()
            ))
            .unwrap()
        );
        assert_eq!(receipt["error"]["outcome"], "indeterminate");
        assert_eq!(receipt["error"]["side_effects"], "possible");
        assert_eq!(receipt["error"]["recovery"]["same_arguments"], "safe");
        assert!(
            receipt["error"]["recovery"]["guidance"]
                .as_str()
                .unwrap()
                .contains("same idempotency key")
        );
    }

    #[test]
    fn owned_acquisition_validation_preserves_payload_allocation() {
        let acquisition = acquisition("zero-copy", "repo-1");
        let pointer = acquisition.files[0].bytes.as_ptr();
        let capacity = acquisition.files[0].bytes.capacity();
        let validated =
            labby_runtime::artifacts::materialize_acquired_skill_owned(acquisition).unwrap();
        let bytes = &validated.resources["skill://labby/zero-copy/SKILL.md"];
        assert_eq!(bytes.as_ptr(), pointer);
        assert_eq!(bytes.capacity(), capacity);
    }

    struct BarrierRepository {
        value: ArtifactAcquisition,
        calls: Arc<AtomicUsize>,
        barrier: Arc<tokio::sync::Barrier>,
    }

    impl RepositoryConnection for BarrierRepository {
        fn acquire_exact<'a>(
            &'a self,
            _repository: &'a str,
            _artifact_id: &'a str,
            _object_id: &'a str,
        ) -> RepositoryFuture<'a> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            Box::pin(async move {
                self.barrier.wait().await;
                Ok(self.value.clone())
            })
        }
    }

    struct FakeRepository {
        value: Result<ArtifactAcquisition, &'static str>,
        calls: Arc<AtomicUsize>,
    }

    #[derive(Clone)]
    struct HermeticTransport {
        acquisition: ArtifactAcquisition,
    }

    impl ArtifactAcquisitionTransport for HermeticTransport {
        fn fetch<'a>(
            &'a self,
            _request: &'a ExactArtifactRequest,
            _deadlines: ArtifactTransportDeadlines,
            gate: &'a mut ArtifactTransferGate,
        ) -> ArtifactTransportFuture<'a> {
            Box::pin(async move {
                gate.observe_peer(IpAddr::V4(Ipv4Addr::new(8, 8, 8, 8)))?;
                for file in &self.acquisition.files {
                    let component = self
                        .acquisition
                        .interchange
                        .revision
                        .components
                        .iter()
                        .find(|component| component.path == file.path)
                        .expect("fixture component");
                    gate.begin_file(&file.path, component.size, component.digest.clone())
                        .await?;
                    gate.write_chunk(&file.bytes).await?;
                    gate.finish_file().await?;
                }
                Ok(self.acquisition.interchange.clone())
            })
        }
    }

    struct HermeticRepository {
        provider: ExactArtifactProvider<HermeticTransport>,
        calls: Arc<AtomicUsize>,
    }

    impl RepositoryConnection for HermeticRepository {
        fn acquire_exact<'a>(
            &'a self,
            repository: &'a str,
            artifact_id: &'a str,
            object_id: &'a str,
        ) -> RepositoryFuture<'a> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            Box::pin(async move {
                self.provider
                    .acquire_exact(&ExactArtifactRequest {
                        source_id: repository.to_owned(),
                        artifact_id: artifact_id.to_owned(),
                        revision_id: object_id.to_owned(),
                        endpoint: url::Url::parse("https://repository.invalid/v1/artifacts/exact")
                            .expect("fixture URL"),
                        credential_origin: None,
                        pinned_addresses: BTreeSet::from([IpAddr::V4(Ipv4Addr::new(8, 8, 8, 8))]),
                        trusted_private_addresses: BTreeSet::new(),
                    })
                    .await
            })
        }
    }

    impl RepositoryConnection for FakeRepository {
        fn acquire_exact<'a>(
            &'a self,
            _repository: &'a str,
            _artifact_id: &'a str,
            _object_id: &'a str,
        ) -> RepositoryFuture<'a> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            Box::pin(async move { self.value.clone().map_err(ArtifactError::Conflict) })
        }
    }

    #[tokio::test]
    async fn import_gate_queue_timeout_is_typed_busy_and_releases_cleanly() {
        let coordinator = ImportCoordinator::new(None);
        let scope = "same-import-scope";
        let held = coordinator.import_gates[ImportCoordinator::import_gate_index(scope)]
            .lock()
            .await;
        let saturated = coordinator
            .acquire_import_gate(scope, Duration::from_millis(1))
            .await;
        assert!(matches!(
            saturated,
            Err(ImportAdapterError::Artifact(ArtifactError::Busy))
        ));
        drop(held);
        let reacquired = coordinator
            .acquire_import_gate(scope, Duration::from_secs(1))
            .await;
        assert!(reacquired.is_ok(), "released import gate must be reusable");
    }

    #[tokio::test]
    async fn unrelated_import_scopes_do_not_share_one_global_gate() {
        let coordinator = ImportCoordinator::new(None);
        let first = "slow-import-scope";
        let first_index = ImportCoordinator::import_gate_index(first);
        let second = (0..1_000)
            .map(|index| format!("unrelated-import-{index}"))
            .find(|scope| ImportCoordinator::import_gate_index(scope) != first_index)
            .expect("fixed stripe set has an unrelated scope");
        let held = coordinator.import_gates[first_index].lock().await;
        let unrelated = coordinator
            .acquire_import_gate(&second, Duration::from_millis(50))
            .await;
        assert!(
            unrelated.is_ok(),
            "unrelated import must not queue behind the held stripe"
        );
        drop(held);
    }

    #[tokio::test]
    async fn independent_coordinators_converge_after_concurrent_provider_fetches() {
        let root = tempfile::tempdir().unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(root.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        }
        let access_path = root.path().join("access.db");
        let access_store = AccessStore::open(access_path.clone()).await.unwrap();
        let identity = VerifiedIdentity::external(
            Authenticator::BrowserSession,
            "https://accounts.google.com",
            "concurrent-owner",
        )
        .unwrap();
        access_store
            .bootstrap_owner(
                BootstrapOwnerInput::new(identity.clone(), "Local", "Default").unwrap(),
            )
            .await
            .unwrap();
        drop(access_store);
        let runtime = AccessRuntime::initialize(access_path).await;
        let caller = || {
            SkillLibraryCaller::new(
                identity.clone(),
                [],
                SkillLibraryTransport::browser(true, true),
            )
        };
        let store = Arc::new(
            labby_runtime::artifacts::ArtifactStore::new(root.path().join("artifacts")).unwrap(),
        );
        let projection: Arc<
            dyn GenerationProjection<crate::skills::registry::FirstPartyGeneration>,
        > = Arc::new(ArtifactFirstPartyProjection::default());
        let initial = projection
            .prepare(&store, &store.library_snapshot().unwrap(), None)
            .unwrap();
        let service = SkillLibraryService::new(
            Arc::clone(&store),
            BoundedBlockingExecutor::new(4, Duration::from_secs(1), Duration::from_secs(10))
                .unwrap(),
            Arc::new(ActivationCoordinator::new(initial, 0)),
            projection,
        );
        let acquired = acquisition("cross-coordinator", "repo-1");
        let artifact_id = acquired.interchange.descriptor.id.clone();
        let revision_id = acquired.interchange.revision.id.clone();
        let calls = Arc::new(AtomicUsize::new(0));
        let barrier = Arc::new(tokio::sync::Barrier::new(2));
        let coordinator = || {
            ImportCoordinator::new(Some(Arc::new(BarrierRepository {
                value: acquired.clone(),
                calls: Arc::clone(&calls),
                barrier: Arc::clone(&barrier),
            })))
        };
        let first = coordinator();
        let second = coordinator();
        let source = || ImportSource {
            repository: "repo-1".to_owned(),
            artifact_id: artifact_id.clone(),
            object_id: revision_id.clone(),
        };
        let first_correlation = SkillLibraryCorrelationId::parse("cross-coordinator-a").unwrap();
        let second_correlation = SkillLibraryCorrelationId::parse("cross-coordinator-b").unwrap();
        let (a, b) = tokio::join!(
            first.import(
                &service,
                &runtime,
                caller(),
                "bootstrap-default",
                source(),
                0,
                "cross-coordinator-key".to_owned(),
                &first_correlation,
            ),
            second.import(
                &service,
                &runtime,
                caller(),
                "bootstrap-default",
                source(),
                0,
                "cross-coordinator-key".to_owned(),
                &second_correlation,
            )
        );
        let a = a.unwrap();
        let b = b.unwrap();
        let outcomes = [a["outcome"].as_str(), b["outcome"].as_str()];
        assert!(
            outcomes.contains(&Some("committed")),
            "outcomes: {outcomes:?}"
        );
        assert!(
            outcomes.contains(&Some("replayed")),
            "outcomes: {outcomes:?}"
        );
        assert_eq!(
            calls.load(Ordering::SeqCst),
            2,
            "both coordinators may fetch"
        );
        assert_eq!(store.library_snapshot().unwrap().version, 1);
    }

    #[tokio::test]
    async fn legacy_import_receipt_replays_after_source_digest_upgrade() {
        let root = tempfile::tempdir().unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(root.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        }
        let access_path = root.path().join("access.db");
        let access_store = AccessStore::open(access_path.clone()).await.unwrap();
        let identity = VerifiedIdentity::external(
            Authenticator::BrowserSession,
            "https://accounts.google.com",
            "legacy-owner",
        )
        .unwrap();
        access_store
            .bootstrap_owner(
                BootstrapOwnerInput::new(identity.clone(), "Local", "Default").unwrap(),
            )
            .await
            .unwrap();
        drop(access_store);
        let runtime = AccessRuntime::initialize(access_path).await;
        let caller = || {
            SkillLibraryCaller::new(
                identity.clone(),
                [],
                SkillLibraryTransport::browser(true, true),
            )
        };
        let store = Arc::new(
            labby_runtime::artifacts::ArtifactStore::new(root.path().join("artifacts")).unwrap(),
        );
        let projection: Arc<
            dyn GenerationProjection<crate::skills::registry::FirstPartyGeneration>,
        > = Arc::new(ArtifactFirstPartyProjection::default());
        let initial = projection
            .prepare(&store, &store.library_snapshot().unwrap(), None)
            .unwrap();
        let service = SkillLibraryService::new(
            Arc::clone(&store),
            BoundedBlockingExecutor::new(2, Duration::from_secs(1), Duration::from_secs(10))
                .unwrap(),
            Arc::new(ActivationCoordinator::new(initial, 0)),
            projection,
        );
        let service = service.with_fault_injector(Arc::new(
            crate::dispatch::skill_library::blocking::FaultStage::AfterCommitBeforeSwap,
        ));
        let acquired = acquisition("legacy-import", "repo-1");
        let artifact_id = acquired.interchange.descriptor.id.clone();
        let revision_id = acquired.interchange.revision.id.clone();
        let key = "legacy-import-key";
        let legacy_digest = labby_runtime::artifacts::canonical_json::digest(&json!({
            "action":"artifacts.import",
            "artifact_id":artifact_id,
            "revision_id":revision_id,
            "expected_library_version":0,
            "idempotency_key":key,
        }))
        .unwrap();
        let interrupted = service
            .import_acquired(
                &runtime,
                caller(),
                "bootstrap-default",
                acquired.clone(),
                legacy_digest,
                0,
                key.to_owned(),
                &SkillLibraryCorrelationId::parse("legacy-import-seed").unwrap(),
            )
            .await
            .unwrap_err();
        assert!(matches!(
            interrupted,
            SkillLibraryDispatchError::InjectedFault(_)
        ));
        assert!(matches!(
            service.publication.health(),
            crate::dispatch::skill_library::dispatch::PublicationHealth::Degraded {
                committed_library_version: 1,
                ..
            }
        ));
        let calls = Arc::new(AtomicUsize::new(0));
        let coordinator = ImportCoordinator::new(Some(Arc::new(FakeRepository {
            value: Ok(acquired),
            calls: Arc::clone(&calls),
        })));
        let replayed = coordinator
            .import(
                &service,
                &runtime,
                caller(),
                "bootstrap-default",
                ImportSource {
                    repository: "repo-1".to_owned(),
                    artifact_id,
                    object_id: revision_id,
                },
                0,
                key.to_owned(),
                &SkillLibraryCorrelationId::parse("legacy-import-replay").unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(replayed["outcome"], "replayed");
        assert_eq!(
            service.publication.health(),
            crate::dispatch::skill_library::dispatch::PublicationHealth::Ready {
                library_version: 1
            }
        );
        assert_eq!(
            calls.load(Ordering::SeqCst),
            1,
            "legacy fallback verifies exact bytes once"
        );
        assert_eq!(store.library_snapshot().unwrap().version, 1);
    }

    #[tokio::test]
    async fn exact_sources_import_idempotently_then_run_entirely_local() {
        let root = tempfile::tempdir().unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(root.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        }
        let access_path = root.path().join("access.db");
        let access_store = AccessStore::open(access_path.clone()).await.unwrap();
        let identity = VerifiedIdentity::external(
            Authenticator::BrowserSession,
            "https://accounts.google.com",
            "owner-subject",
        )
        .unwrap();
        access_store
            .bootstrap_owner(
                BootstrapOwnerInput::new(identity.clone(), "Local", "Default").unwrap(),
            )
            .await
            .unwrap();
        drop(access_store);
        let runtime = AccessRuntime::initialize(access_path).await;
        let caller = || {
            SkillLibraryCaller::new(
                identity.clone(),
                [],
                SkillLibraryTransport::browser(true, true),
            )
        };

        let store = Arc::new(
            labby_runtime::artifacts::ArtifactStore::new(root.path().join("artifacts")).unwrap(),
        );
        let projection: Arc<
            dyn GenerationProjection<crate::skills::registry::FirstPartyGeneration>,
        > = Arc::new(ArtifactFirstPartyProjection::default());
        let initial = projection
            .prepare(&store, &store.library_snapshot().unwrap(), None)
            .unwrap();
        let publication = Arc::new(ActivationCoordinator::new(initial, 0));
        let service = SkillLibraryService::new(
            Arc::clone(&store),
            BoundedBlockingExecutor::new(2, Duration::from_secs(1), Duration::from_secs(10))
                .unwrap(),
            publication,
            projection,
        );

        let second = acquisition("second-import", "repo-2");
        let second_id = second.interchange.descriptor.id.clone();
        let second_revision = second.interchange.revision.id.clone();
        assert!(matches!(
            service
                .dispatch(
                    &runtime,
                    caller(),
                    "bootstrap-default",
                    "artifacts.import",
                    json!({
                        "acquisition": {
                            "interchange": second.interchange.clone(),
                            "files": second.files.iter().map(|file| json!({
                                "path": file.path,
                                "content": String::from_utf8_lossy(&file.bytes)
                            })).collect::<Vec<_>>()
                        },
                        "expected_library_version": 0,
                        "idempotency_key": "raw-public-payload"
                    }),
                    &SkillLibraryCorrelationId::parse("raw-public-import").unwrap(),
                )
                .await,
            Err(SkillLibraryDispatchError::InvalidParams)
        ));
        let second_calls = Arc::new(AtomicUsize::new(0));
        let repository = acquisition("repo-import", "repo-1");
        let repository_revision = repository.interchange.revision.id.clone();
        let repository_id = repository.interchange.descriptor.id.clone();
        let repository_calls = Arc::new(AtomicUsize::new(0));
        let repository_staging = root.path().join("repository-staging");
        std::fs::create_dir(&repository_staging).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(&repository_staging, std::fs::Permissions::from_mode(0o700))
                .unwrap();
        }
        let repository_provider = ExactArtifactProvider::new(
            HermeticTransport {
                acquisition: repository,
            },
            &repository_staging,
            ArtifactFetchPolicy::default(),
        )
        .unwrap();
        let mut coordinator = ImportCoordinator::new(Some(Arc::new(HermeticRepository {
            provider: repository_provider,
            calls: Arc::clone(&repository_calls),
        })));
        coordinator.repository.insert(
            "repo-2".to_owned(),
            Arc::new(FakeRepository {
                value: Ok(second),
                calls: Arc::clone(&second_calls),
            }),
        );

        let source = || SourceSelector::Repository {
            connection_id: "repo-2".to_owned(),
            artifact_id: second_id.clone(),
            revision_id: second_revision.clone(),
        };
        let first_correlation = SkillLibraryCorrelationId::parse("second-import-1").unwrap();
        let concurrent_correlation =
            SkillLibraryCorrelationId::parse("second-import-concurrent").unwrap();
        let (first, concurrent) = tokio::join!(
            coordinator.import_selected(
                &service,
                &runtime,
                caller(),
                "bootstrap-default",
                source(),
                0,
                "second-import-key".to_owned(),
                &first_correlation,
            ),
            coordinator.import_selected(
                &service,
                &runtime,
                caller(),
                "bootstrap-default",
                source(),
                0,
                "second-import-key".to_owned(),
                &concurrent_correlation,
            )
        );
        let first = first.unwrap();
        let concurrent = concurrent.unwrap();
        let outcomes = [first["outcome"].as_str(), concurrent["outcome"].as_str()];
        assert!(outcomes.contains(&Some("committed")));
        assert!(outcomes.contains(&Some("replayed")));
        assert_eq!(second_calls.load(Ordering::SeqCst), 1);
        let second_local_id = first["artifact_id"].as_str().unwrap().to_owned();
        let replay = coordinator
            .import(
                &service,
                &runtime,
                caller(),
                "bootstrap-default",
                ImportSource {
                    repository: "repo-2".to_owned(),
                    artifact_id: second_id.clone(),
                    object_id: second_revision.clone(),
                },
                0,
                "second-import-key".to_owned(),
                &SkillLibraryCorrelationId::parse("second-import-1").unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(replay["outcome"], "replayed");
        assert_eq!(
            second_calls.load(Ordering::SeqCst),
            1,
            "a committed identical retry must use its durable receipt without refetching the source"
        );
        assert_eq!(store.library_snapshot().unwrap().version, 1);
        let reopened_projection: Arc<
            dyn GenerationProjection<crate::skills::registry::FirstPartyGeneration>,
        > = Arc::new(ArtifactFirstPartyProjection::default());
        let reopened_initial = reopened_projection
            .prepare(&store, &store.library_snapshot().unwrap(), None)
            .unwrap();
        let reopened_service = SkillLibraryService::new(
            Arc::clone(&store),
            BoundedBlockingExecutor::new(2, Duration::from_secs(1), Duration::from_secs(10))
                .unwrap(),
            Arc::new(ActivationCoordinator::new(reopened_initial, 0)),
            reopened_projection,
        );
        let reopened_replay = coordinator
            .import(
                &reopened_service,
                &runtime,
                caller(),
                "bootstrap-default",
                ImportSource {
                    repository: "repo-2".to_owned(),
                    artifact_id: second_id.clone(),
                    object_id: second_revision.clone(),
                },
                0,
                "second-import-key".to_owned(),
                &SkillLibraryCorrelationId::parse("second-import-reopened").unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(reopened_replay["outcome"], "replayed");
        assert_eq!(
            second_calls.load(Ordering::SeqCst),
            1,
            "durable replay must survive service reconstruction"
        );

        let repo_result = coordinator
            .import(
                &service,
                &runtime,
                caller(),
                "bootstrap-default",
                ImportSource {
                    repository: "repo-1".to_owned(),
                    artifact_id: repository_id.clone(),
                    object_id: repository_revision.clone(),
                },
                1,
                "second-import-key".to_owned(),
                &SkillLibraryCorrelationId::parse("repo-import-2").unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(repo_result["outcome"], "committed");
        assert_eq!(repository_calls.load(Ordering::SeqCst), 1);
        let repository_local_id = repo_result["artifact_id"].as_str().unwrap().to_owned();
        let repo_replay = coordinator
            .import(
                &service,
                &runtime,
                caller(),
                "bootstrap-default",
                ImportSource {
                    repository: "repo-1".to_owned(),
                    artifact_id: repository_id.clone(),
                    object_id: repository_revision.clone(),
                },
                1,
                "second-import-key".to_owned(),
                &SkillLibraryCorrelationId::parse("repo-import-replay").unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(repo_replay["outcome"], "replayed");
        assert_eq!(
            repository_calls.load(Ordering::SeqCst),
            1,
            "a committed repository retry must not reacquire the object"
        );
        let changed_binding = coordinator
            .import(
                &service,
                &runtime,
                caller(),
                "bootstrap-default",
                ImportSource {
                    repository: "repo-1".to_owned(),
                    artifact_id: repository_id.clone(),
                    object_id: format!("sha256:{}", "f".repeat(64)),
                },
                1,
                "second-import-key".to_owned(),
                &SkillLibraryCorrelationId::parse("repo-import-binding-change").unwrap(),
            )
            .await;
        assert!(
            matches!(
                &changed_binding,
                Err(ImportAdapterError::Artifact(ArtifactError::Conflict(
                    "provider_revision_binding_mismatch"
                )))
            ),
            "unexpected changed binding result: {changed_binding:?}"
        );
        assert_eq!(
            repository_calls.load(Ordering::SeqCst),
            2,
            "a different selector must be verified, never replay an unrelated receipt"
        );
        assert_eq!(store.library_snapshot().unwrap().records.len(), 2);
        let repository_record = store
            .library_snapshot()
            .unwrap()
            .records
            .into_values()
            .find(|record| record.artifact_id == repository_local_id)
            .expect("repository import in local library");
        assert_eq!(
            repository_record.provenance_provider.as_deref(),
            Some("repository")
        );
        let repository_list = service
            .dispatch(
                &runtime,
                caller(),
                "bootstrap-default",
                "artifacts.list",
                json!({}),
                &SkillLibraryCorrelationId::parse("list-provenance-3").unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(
            repository_list["items"]
                .as_array()
                .unwrap()
                .iter()
                .find(|item| item["artifact_id"] == repository_local_id)
                .unwrap()["provenance"]["source"],
            "repository"
        );
        assert_eq!(std::fs::read_dir(&repository_staging).unwrap().count(), 0);
        assert!(matches!(
            coordinator
                .import(
                    &service,
                    &runtime,
                    caller(),
                    "bootstrap-default",
                    ImportSource {
                        repository: "repo-2".to_owned(),
                        artifact_id: second_id.clone(),
                        object_id: second_revision.clone(),
                    },
                    2,
                    "collision-key".to_owned(),
                    &SkillLibraryCorrelationId::parse("collision-3").unwrap(),
                )
                .await,
            Err(ImportAdapterError::Dispatch(
                SkillLibraryDispatchError::Artifact(ArtifactError::Conflict("artifact_exists"))
            ))
        ));

        let batch_acquisition = acquisition("batch-import", "repo-1");
        let batch_artifact_id = batch_acquisition.interchange.descriptor.id.clone();
        let batch_revision_id = batch_acquisition.interchange.revision.id.clone();
        let batch_calls = Arc::new(AtomicUsize::new(0));
        let batch_coordinator = ImportCoordinator::new(Some(Arc::new(FakeRepository {
            value: Ok(batch_acquisition),
            calls: Arc::clone(&batch_calls),
        })));
        let batch_source = SourceSelector::Repository {
            connection_id: "repo-1".to_owned(),
            artifact_id: batch_artifact_id,
            revision_id: batch_revision_id,
        };
        let batch = batch_coordinator
            .import_batch_selected(
                &service,
                &runtime,
                caller(),
                "bootstrap-default",
                vec![batch_source.clone(), batch_source],
                2,
                "x".repeat(super::super::params::MAX_IDEMPOTENCY_KEY_BYTES),
                &SkillLibraryCorrelationId::parse("batch-partial-4").unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(batch["imported"], 1);
        assert_eq!(batch["items"].as_array().unwrap().len(), 1);
        assert_eq!(batch["failed_index"], 1);
        assert_eq!(batch["error"]["kind"], "conflict");
        assert_eq!(batch["committed_library_version"], 3);
        assert_eq!(batch["atomic"], false);
        assert_eq!(batch_calls.load(Ordering::SeqCst), 2);

        let calls_before_unplug = (
            second_calls.load(Ordering::SeqCst),
            repository_calls.load(Ordering::SeqCst),
        );
        drop(coordinator);
        service
            .dispatch(
                &runtime,
                caller(),
                "bootstrap-default",
                "artifacts.activate",
                json!({
                    "artifact_id": second_local_id.clone(),
                    "expected_revision_id": second_revision.clone(),
                    "expected_library_version": 3,
                    "idempotency_key": "activate-local"
                }),
                &SkillLibraryCorrelationId::parse("activate-local-4").unwrap(),
            )
            .await
            .unwrap();
        let list = service
            .dispatch(
                &runtime,
                caller(),
                "bootstrap-default",
                "artifacts.list",
                json!({}),
                &SkillLibraryCorrelationId::parse("list-local-5").unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(list["items"].as_array().unwrap().len(), 3);
        let get = service
            .dispatch(
                &runtime,
                caller(),
                "bootstrap-default",
                "artifacts.get",
                json!({"artifact_id": second_local_id.clone()}),
                &SkillLibraryCorrelationId::parse("get-local-6").unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(get["name"], "second-import");
        let read = service
            .dispatch(
                &runtime,
                caller(),
                "bootstrap-default",
                "artifacts.read",
                json!({
                    "artifact_id": second_local_id,
                    "revision_id": second_revision,
                    "path": "SKILL.md"
                }),
                &SkillLibraryCorrelationId::parse("read-local-7").unwrap(),
            )
            .await
            .unwrap();
        assert!(read["text"].as_str().unwrap().contains("second-import"));
        assert_eq!(
            calls_before_unplug,
            (
                second_calls.load(Ordering::SeqCst),
                repository_calls.load(Ordering::SeqCst)
            )
        );
    }

    #[tokio::test]
    async fn repository_product_boundary_preserves_typed_source_failures() {
        let calls = Arc::new(AtomicUsize::new(0));
        let coordinator = ImportCoordinator::new(Some(Arc::new(FakeRepository {
            value: Err("source_authorization_expired"),
            calls: Arc::clone(&calls),
        })));
        assert!(matches!(
            coordinator
                .acquire(ImportSource {
                    repository: "repo-1".to_owned(),
                    artifact_id: "source-artifact".to_owned(),
                    object_id: "sha256:exact".to_owned(),
                },)
                .await,
            Err(ImportAdapterError::Artifact(ArtifactError::Conflict(
                "source_authorization_expired"
            )))
        ));
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert!(matches!(
            coordinator
                .acquire(ImportSource {
                    repository: "repo-1".to_owned(),
                    artifact_id: "source-artifact".to_owned(),
                    object_id: "main".to_owned(),
                },)
                .await,
            Err(ImportAdapterError::Artifact(
                ArtifactError::InvalidField { .. }
            ))
        ));
        assert_eq!(calls.load(Ordering::SeqCst), 1);

        let timeout = ImportCoordinator::new(Some(Arc::new(FakeRepository {
            value: Err("provider_timeout"),
            calls: Arc::new(AtomicUsize::new(0)),
        })));
        assert!(matches!(
            timeout
                .acquire(ImportSource {
                    repository: "repo-1".to_owned(),
                    artifact_id: "source-artifact".to_owned(),
                    object_id: "sha256:exact".to_owned(),
                },)
                .await,
            Err(ImportAdapterError::Artifact(ArtifactError::Conflict(
                "provider_timeout"
            )))
        ));

        let mut partial = acquisition("partial", "repo-1");
        let object_id = partial.interchange.revision.id.clone();
        partial.files.clear();
        let partial = ImportCoordinator::new(Some(Arc::new(FakeRepository {
            value: Ok(partial),
            calls: Arc::new(AtomicUsize::new(0)),
        })));
        assert!(matches!(
            partial
                .acquire(ImportSource {
                    repository: "repo-1".to_owned(),
                    artifact_id: "source-artifact".to_owned(),
                    object_id,
                },)
                .await,
            Err(ImportAdapterError::Artifact(
                ArtifactError::InvalidField { .. }
            ))
        ));

        let mut tampered = acquisition("tampered", "repo-1");
        let object_id = tampered.interchange.revision.id.clone();
        tampered.files[0].bytes.push(b'!');
        let tampered = ImportCoordinator::new(Some(Arc::new(FakeRepository {
            value: Ok(tampered),
            calls: Arc::new(AtomicUsize::new(0)),
        })));
        assert!(matches!(
            tampered
                .acquire(ImportSource {
                    repository: "repo-1".to_owned(),
                    artifact_id: "source-artifact".to_owned(),
                    object_id,
                },)
                .await,
            Err(ImportAdapterError::Artifact(ArtifactError::Conflict(
                "provider_file_size_mismatch" | "provider_file_digest_mismatch"
            )))
        ));
    }

    #[tokio::test]
    async fn local_only_config_has_a_typed_non_fallback_source_failure() {
        let root = tempfile::tempdir().unwrap();
        let coordinator = ImportCoordinator::from_config(
            &crate::config::ArtifactPreferences::default(),
            root.path(),
        )
        .unwrap();
        assert!(matches!(
            coordinator
                .acquire(ImportSource {
                    repository: "missing".to_owned(),
                    artifact_id: "artifact".to_owned(),
                    object_id: format!("sha256:{}", "0".repeat(64)),
                },)
                .await,
            Err(ImportAdapterError::SourceUnavailable)
        ));
    }

    #[test]
    fn resolved_config_installs_a_guarded_source_without_io() {
        drop(rustls::crypto::ring::default_provider().install_default());
        let root = tempfile::tempdir().unwrap();
        let coordinator = ImportCoordinator::from_config(
            &crate::config::ArtifactPreferences {
                sources: vec![crate::config::ArtifactSourceConfig {
                    id: "repository-primary".to_owned(),
                    kind: crate::config::ArtifactSourceKind::Repository,
                    endpoint: "https://repository-primary.example/v1/exact".to_owned(),
                    control_plane_url: None,
                    pinned_addresses: vec![IpAddr::V4(Ipv4Addr::new(8, 8, 8, 8))],
                    bearer_token_env: None,
                }],
                ..Default::default()
            },
            root.path(),
        )
        .unwrap();
        assert_eq!(coordinator.connection_ids(), ["repository-primary"]);
    }

    /// A source pinned to a LAN reverse proxy (e.g. SWAG terminating TLS for
    /// the repository hostname) configures only when
    /// `[artifacts.private_hosts]` grants that exact address for that host.
    #[test]
    fn private_pinned_source_requires_a_private_hosts_grant() {
        use std::net::{IpAddr, Ipv4Addr};

        drop(rustls::crypto::ring::default_provider().install_default());
        let root = tempfile::tempdir().unwrap();
        let lan = IpAddr::V4(Ipv4Addr::new(10, 1, 0, 8));
        let config = crate::config::ArtifactPreferences {
            sources: vec![crate::config::ArtifactSourceConfig {
                id: "public".to_owned(),
                kind: crate::config::ArtifactSourceKind::Repository,
                endpoint: "https://repo.example/api/artifacts/exact".to_owned(),
                control_plane_url: None,
                pinned_addresses: vec![lan],
                bearer_token_env: None,
            }],
            ..Default::default()
        };
        let no_env = |_: &str| None;

        assert!(matches!(
            ImportCoordinator::from_config_with_env(
                &config,
                root.path(),
                &no_env,
                &BTreeMap::new()
            ),
            Err(ArtifactError::UnsafePath("provider_dns_address"))
        ));
        let other_host = BTreeMap::from([("elsewhere.example".to_owned(), BTreeSet::from([lan]))]);
        assert!(
            ImportCoordinator::from_config_with_env(&config, root.path(), &no_env, &other_host)
                .is_err()
        );
        let granted = BTreeMap::from([("repo.example".to_owned(), BTreeSet::from([lan]))]);
        let coordinator =
            ImportCoordinator::from_config_with_env(&config, root.path(), &no_env, &granted)
                .unwrap();
        assert!(coordinator.repository.contains_key("public"));
    }

    /// A source that fails validation leaves nothing under the acquisition
    /// root: a staging directory exists only for a connection that was built.
    #[test]
    fn rejected_source_leaves_no_staging_directory() {
        drop(rustls::crypto::ring::default_provider().install_default());
        let root = tempfile::tempdir().unwrap();
        let config: crate::config::LabConfig = toml::from_str(
            r#"
[[artifacts.sources]]
id = "ungranted-pin"
kind = "repository"
endpoint = "https://repo.example.com/api/artifacts/exact"
pinned_addresses = ["10.1.0.8"]
[[artifacts.sources]]
id = "plain-http"
kind = "repository"
endpoint = "http://repo.example.com/api/artifacts/exact"
pinned_addresses = ["8.8.8.8"]
"#,
        )
        .unwrap();
        let imports =
            ImportCoordinator::from_host_config_with_env(&config, root.path(), &|_| None).unwrap();
        assert_eq!(imports.connection_ids(), Vec::<String>::new());
        for id in ["ungranted-pin", "plain-http"] {
            assert!(
                !root.path().join(id).exists(),
                "{id} was rejected and must not get a staging directory"
            );
        }
    }

    #[test]
    fn duplicate_connection_ids_are_rejected() {
        use std::net::{IpAddr, Ipv4Addr};

        drop(rustls::crypto::ring::default_provider().install_default());
        let root = tempfile::tempdir().unwrap();
        let source = crate::config::ArtifactSourceConfig {
            id: "duplicate-source".to_owned(),
            kind: crate::config::ArtifactSourceKind::Repository,
            endpoint: "https://repo.example/v1/exact".to_owned(),
            control_plane_url: None,
            pinned_addresses: vec![IpAddr::V4(Ipv4Addr::new(8, 8, 8, 8))],
            bearer_token_env: None,
        };
        let config = crate::config::ArtifactPreferences {
            sources: vec![source.clone(), source],
            ..Default::default()
        };

        assert!(matches!(
            ImportCoordinator::from_config(&config, root.path()),
            Err(ArtifactError::Conflict("duplicate_import_connection_id"))
        ));
    }

    #[tokio::test]
    async fn missing_provider_credential_keeps_local_coordinator_available() {
        let root = tempfile::tempdir().unwrap();
        let missing_env = format!(
            "LABBY_TEST_MISSING_ARTIFACT_SECRET_{}_{}",
            std::process::id(),
            root.path().display()
        )
        .replace(['/', '.', '-'], "_");
        assert!(std::env::var_os(&missing_env).is_none());
        let config = crate::config::ArtifactPreferences {
            sources: vec![crate::config::ArtifactSourceConfig {
                id: "credential-pending".to_owned(),
                kind: crate::config::ArtifactSourceKind::Repository,
                endpoint: "https://repo.example/v1/exact".to_owned(),
                control_plane_url: None,
                pinned_addresses: vec![IpAddr::V4(Ipv4Addr::new(8, 8, 8, 8))],
                bearer_token_env: Some(missing_env),
            }],
            ..Default::default()
        };

        let coordinator = ImportCoordinator::from_config(&config, root.path()).unwrap();
        assert!(matches!(
            coordinator
                .acquire(ImportSource {
                    repository: "credential-pending".to_owned(),
                    artifact_id: "artifact".to_owned(),
                    object_id: format!("sha256:{}", "0".repeat(64)),
                },)
                .await,
            Err(ImportAdapterError::SourceUnavailable)
        ));
    }
}

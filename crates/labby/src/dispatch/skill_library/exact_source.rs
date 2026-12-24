//! Exact-revision acquisition adapter for configured repository sources.

use std::collections::BTreeSet;
use std::future::Future;
use std::net::IpAddr;
use std::pin::Pin;
use std::sync::Arc;

use labby_runtime::artifacts::provider::{
    ArtifactFetchPolicy, ArtifactSourceCredential, ExactArtifactRequest,
    GuardedExactArtifactProvider, GuardedHttpTransport,
};
use labby_runtime::artifacts::{ArtifactAcquisition, ArtifactError};
use url::Url;

pub(super) type ExactFuture<'a> =
    Pin<Box<dyn Future<Output = Result<ArtifactAcquisition, ArtifactError>> + Send + 'a>>;

pub(super) trait ExactProvider: Send + Sync {
    fn acquire(&self, artifact_id: String, revision_id: String) -> ExactFuture<'_>;
}

struct RuntimeSource {
    provider: GuardedExactArtifactProvider,
    source_id: String,
    endpoint: Url,
    credential_origin: Option<Url>,
    pinned_addresses: BTreeSet<IpAddr>,
    trusted_private_addresses: BTreeSet<IpAddr>,
}

impl ExactProvider for RuntimeSource {
    fn acquire(&self, artifact_id: String, revision_id: String) -> ExactFuture<'_> {
        Box::pin(async move {
            self.provider
                .acquire_exact(&ExactArtifactRequest {
                    source_id: self.source_id.clone(),
                    artifact_id,
                    revision_id,
                    endpoint: self.endpoint.clone(),
                    credential_origin: self.credential_origin.clone(),
                    pinned_addresses: self.pinned_addresses.clone(),
                    trusted_private_addresses: self.trusted_private_addresses.clone(),
                })
                .await
        })
    }
}

/// Server-held repository authority. Selectors never contain credentials, endpoints, or paths.
#[derive(Clone)]
pub(crate) struct ExactSourceConnection {
    provider: Arc<dyn ExactProvider>,
    source_id: String,
}

impl ExactSourceConnection {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn configured(
        source_id: impl Into<String>,
        endpoint: Url,
        credential: Option<ArtifactSourceCredential>,
        pinned_addresses: BTreeSet<IpAddr>,
        trusted_private_addresses: BTreeSet<IpAddr>,
        staging_root: impl Into<std::path::PathBuf>,
        policy: ArtifactFetchPolicy,
    ) -> Result<Self, ArtifactError> {
        let source_id = source_id.into();
        let transport = GuardedHttpTransport::new(
            endpoint.clone(),
            pinned_addresses.clone(),
            trusted_private_addresses.clone(),
            credential,
            &policy,
        )?;
        // Only a validated connection gets a staging directory, so a rejected
        // source leaves nothing under the acquisition root. The provider
        // requires the directory to be private before it accepts it.
        let staging_root = staging_root.into();
        std::fs::create_dir_all(&staging_root)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(&staging_root, std::fs::Permissions::from_mode(0o700))?;
        }
        let provider = GuardedExactArtifactProvider::new(transport, staging_root, policy)?;
        // ExactArtifactRequest performs the authoritative URL/DNS/credential validation before IO.
        let credential_origin = Some(endpoint.clone());
        let runtime = RuntimeSource {
            provider,
            source_id: source_id.clone(),
            endpoint,
            credential_origin,
            pinned_addresses,
            trusted_private_addresses,
        };
        Ok(Self {
            provider: Arc::new(runtime),
            source_id,
        })
    }

    #[cfg(test)]
    pub(super) fn fake(provider: Arc<dyn ExactProvider>, source_id: impl Into<String>) -> Self {
        Self {
            provider,
            source_id: source_id.into(),
        }
    }

    pub(crate) async fn acquire_exact(
        &self,
        artifact_id: String,
        revision_id: String,
    ) -> Result<ArtifactAcquisition, ArtifactError> {
        let acquisition = self
            .provider
            .acquire(artifact_id.clone(), revision_id.clone())
            .await?;
        let provenance = &acquisition.interchange.provenance;
        let provenance_matches = provenance.provider.as_deref() == Some("repository")
            && provenance.repository.as_deref() == Some(&self.source_id)
            && provenance.reference.as_deref() == Some(revision_id.as_str());
        if acquisition.interchange.descriptor.id != artifact_id
            || acquisition.interchange.revision.id != revision_id
            || !provenance_matches
        {
            return Err(ArtifactError::Conflict("repository_exact_object_mismatch"));
        }
        Ok(acquisition)
    }

    pub(crate) fn connection_id(&self) -> &str {
        &self.source_id
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use labby_runtime::artifacts::{
        ArtifactPayloadFile, ArtifactProvenance, LogicalSkillFile, materialize_logical_skill,
    };

    use super::*;

    struct FakeSource {
        acquisition: ArtifactAcquisition,
        calls: AtomicUsize,
        denied: bool,
    }

    impl ExactProvider for FakeSource {
        fn acquire(&self, _artifact_id: String, _revision_id: String) -> ExactFuture<'_> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            Box::pin(async move {
                if self.denied {
                    Err(ArtifactError::Conflict("source_authorization_denied"))
                } else {
                    Ok(self.acquisition.clone())
                }
            })
        }
    }

    fn acquisition() -> ArtifactAcquisition {
        let content = "---\nname: exact-demo\ndescription: exact\n---\nbody\n";
        let provenance = ArtifactProvenance {
            provider: Some("repository".to_owned()),
            repository: Some("account-1".to_owned()),
            ..ArtifactProvenance::default()
        };
        let mut materialized = materialize_logical_skill(
            "exact-demo",
            vec![LogicalSkillFile::new("SKILL.md", content)],
            provenance,
        )
        .unwrap();
        materialized.interchange.provenance.reference =
            Some(materialized.interchange.revision.id.clone());
        ArtifactAcquisition {
            interchange: materialized.interchange,
            files: vec![ArtifactPayloadFile {
                path: "SKILL.md".to_owned(),
                bytes: content.as_bytes().to_vec(),
            }],
        }
    }

    #[tokio::test]
    async fn exact_repository_identity_and_source_authorization_are_fail_closed() {
        let expected = acquisition();
        let artifact_id = expected.interchange.descriptor.id.clone();
        let revision_id = expected.interchange.revision.id.clone();
        let provider = Arc::new(FakeSource {
            acquisition: expected.clone(),
            calls: AtomicUsize::new(0),
            denied: false,
        });
        let connection = ExactSourceConnection::fake(provider.clone(), "account-1");
        assert_eq!(
            connection
                .acquire_exact(artifact_id.clone(), revision_id.clone())
                .await
                .unwrap(),
            expected
        );
        assert_eq!(provider.calls.load(Ordering::SeqCst), 1);

        let mut tampered = acquisition();
        tampered.interchange.provenance.repository = Some("other-account".to_owned());
        let connection = ExactSourceConnection::fake(
            Arc::new(FakeSource {
                acquisition: tampered,
                calls: AtomicUsize::new(0),
                denied: false,
            }),
            "account-1",
        );
        assert!(matches!(
            connection
                .acquire_exact(artifact_id.clone(), revision_id.clone())
                .await,
            Err(ArtifactError::Conflict("repository_exact_object_mismatch"))
        ));

        let connection = ExactSourceConnection::fake(
            Arc::new(FakeSource {
                acquisition: acquisition(),
                calls: AtomicUsize::new(0),
                denied: true,
            }),
            "account-1",
        );
        assert!(matches!(
            connection.acquire_exact(artifact_id, revision_id).await,
            Err(ArtifactError::Conflict("source_authorization_denied"))
        ));
    }
}

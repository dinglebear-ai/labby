//! Admission rule for host-configured Artifact sources.
//!
//! `[[artifacts.sources]]` names the repositories `artifacts.import` may read.
//! A source is admitted, or it is disabled with one operator-visible reason.
//!
//! Checks run in one fixed order: id validity, duplicate ids (every copy is
//! disabled), the source kind, the endpoint URL, then `pinned_addresses`
//! against the endpoint host. A private address is admitted only through an
//! exact `[artifacts.private_hosts]` grant for that host; IPv4-mapped IPv6 and
//! cloud metadata addresses are refused outright.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::net::IpAddr;

#[cfg(test)]
use labby_runtime::artifacts::ArtifactError;

use crate::config::{ArtifactPreferences, ArtifactSourceConfig, ArtifactSourceKind, LabConfig};

const MAX_PINNED_ADDRESSES: usize = 32;
const MAX_PRIVATE_HOSTS: usize = 16;

/// Exact private addresses the host granted, by endpoint host name.
pub(crate) type PrivateHosts = BTreeMap<String, BTreeSet<IpAddr>>;

/// A source `artifacts.import` may use.
pub(crate) struct AdmittedArtifactSource<'a> {
    pub(crate) source: &'a ArtifactSourceConfig,
    /// Parsed exact-acquisition endpoint.
    pub(crate) endpoint: url::Url,
    /// Exact private grants for the endpoint host; the acquisition transport
    /// re-checks its pins against these on every request.
    pub(crate) endpoint_private_grants: BTreeSet<IpAddr>,
}

/// A disabled source, with the one reason the operator sees.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RejectedArtifactSource {
    pub(crate) id: String,
    pub(crate) reason: SourceRejection,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum SourceRejection {
    InvalidId,
    DuplicateId,
    RetiredKind,
    InvalidEndpoint,
    PinnedAddresses { host: String },
}

impl fmt::Display for SourceRejection {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidId => f.write_str("connection id is not a valid identifier"),
            Self::DuplicateId => f.write_str("connection id is configured more than once"),
            Self::RetiredKind => f.write_str(
                "kind `depot` is no longer supported; add Depot as an MCP upstream instead",
            ),
            Self::InvalidEndpoint => f.write_str("endpoint is not a URL with a host"),
            Self::PinnedAddresses { host } => write!(
                f,
                "pinned_addresses are not authorized by [artifacts.private_hosts] for the endpoint host `{host}`"
            ),
        }
    }
}

/// The strict test constructor's error, so unit tests can assert the verdict.
#[cfg(test)]
impl RejectedArtifactSource {
    pub(crate) fn to_artifact_error(&self) -> ArtifactError {
        match &self.reason {
            SourceRejection::InvalidId => ArtifactError::InvalidField {
                field: "connection_id",
                reason: "invalid_id",
            },
            SourceRejection::DuplicateId => {
                ArtifactError::Conflict("duplicate_import_connection_id")
            }
            SourceRejection::RetiredKind => ArtifactError::InvalidField {
                field: "source.kind",
                reason: "retired",
            },
            SourceRejection::InvalidEndpoint => ArtifactError::InvalidField {
                field: "source.endpoint",
                reason: "invalid_url",
            },
            SourceRejection::PinnedAddresses { .. } => {
                ArtifactError::UnsafePath("provider_dns_address")
            }
        }
    }
}

/// The admission verdict for one `[[artifacts.sources]]` list.
#[derive(Default)]
pub(crate) struct HostArtifactSources<'a> {
    pub(crate) admitted: Vec<AdmittedArtifactSource<'a>>,
    pub(crate) rejected: Vec<RejectedArtifactSource>,
}

impl HostArtifactSources<'_> {
    /// Emit the one operator-visible warning per disabled source.
    pub(crate) fn warn_rejections(&self) {
        for rejected in &self.rejected {
            tracing::warn!(
                connection_id = %rejected.id,
                reason = %rejected.reason,
                "Artifact source disabled"
            );
        }
    }
}

/// Private-address grants from `[artifacts.private_hosts]`, or from the retired
/// `[depot.private_hosts]` table when the new one is absent. An empty new table
/// revokes every grant.
pub(crate) fn private_hosts(config: &LabConfig) -> Result<&PrivateHosts, &'static str> {
    let hosts = config
        .artifacts
        .private_hosts
        .as_ref()
        .unwrap_or(&config.depot.private_hosts);
    if hosts.len() > MAX_PRIVATE_HOSTS
        || hosts.iter().any(|(host, addresses)| {
            host.is_empty()
                || host.len() > 253
                || addresses.is_empty()
                || addresses.len() > MAX_PINNED_ADDRESSES
        })
    {
        return Err("invalid Artifact private host policy");
    }
    Ok(hosts)
}

/// Admit the host's sources under its private-address grants. An invalid grant
/// table grants nothing.
pub(crate) fn admit_host_sources(config: &LabConfig) -> HostArtifactSources<'_> {
    match private_hosts(config) {
        Ok(hosts) => admit_sources(&config.artifacts, hosts),
        Err(_) => admit_sources(&config.artifacts, &PrivateHosts::new()),
    }
}

/// Admit sources under explicit private-address grants.
pub(crate) fn admit_sources<'a>(
    artifacts: &'a ArtifactPreferences,
    private_hosts: &PrivateHosts,
) -> HostArtifactSources<'a> {
    let mut copies: BTreeMap<&str, usize> = BTreeMap::new();
    for source in &artifacts.sources {
        *copies.entry(source.id.as_str()).or_default() += 1;
    }
    let mut verdict = HostArtifactSources::default();
    for source in &artifacts.sources {
        let duplicated = copies.get(source.id.as_str()).copied().unwrap_or(1) > 1;
        match admit_one(source, duplicated, private_hosts) {
            Ok(source) => verdict.admitted.push(source),
            Err(reason) => {
                let rejected = RejectedArtifactSource {
                    id: source.id.clone(),
                    reason,
                };
                if !verdict.rejected.contains(&rejected) {
                    verdict.rejected.push(rejected);
                }
            }
        }
    }
    verdict
}

fn admit_one<'a>(
    source: &'a ArtifactSourceConfig,
    duplicated: bool,
    private_hosts: &PrivateHosts,
) -> Result<AdmittedArtifactSource<'a>, SourceRejection> {
    labby_runtime::artifacts::validation::validate_id(&source.id, "connection_id")
        .map_err(|_| SourceRejection::InvalidId)?;
    if duplicated {
        return Err(SourceRejection::DuplicateId);
    }
    if source.kind == ArtifactSourceKind::Depot {
        return Err(SourceRejection::RetiredKind);
    }
    let endpoint =
        url::Url::parse(&source.endpoint).map_err(|_| SourceRejection::InvalidEndpoint)?;
    let host = endpoint
        .host_str()
        .ok_or(SourceRejection::InvalidEndpoint)?
        .to_owned();
    let endpoint_private_grants = private_hosts.get(&host).cloned().unwrap_or_default();
    if !pins_are_admissible(&source.pinned_addresses, &endpoint_private_grants) {
        return Err(SourceRejection::PinnedAddresses { host });
    }
    Ok(AdmittedArtifactSource {
        source,
        endpoint,
        endpoint_private_grants,
    })
}

fn pins_are_admissible(addresses: &[IpAddr], grants: &BTreeSet<IpAddr>) -> bool {
    !addresses.is_empty()
        && addresses.len() <= MAX_PINNED_ADDRESSES
        && addresses
            .iter()
            .all(|address| labby_runtime::artifacts::provider::admissible_address(*address, grants))
}

#[cfg(test)]
mod tests {
    use super::*;

    const ENDPOINT: &str = "https://repo.example.com/api/artifacts/exact";

    fn source(id: &str, pin: &str) -> ArtifactSourceConfig {
        ArtifactSourceConfig {
            id: id.to_owned(),
            kind: ArtifactSourceKind::Repository,
            endpoint: ENDPOINT.to_owned(),
            control_plane_url: None,
            pinned_addresses: vec![pin.parse().unwrap()],
            bearer_token_env: None,
        }
    }

    fn preferences(sources: Vec<ArtifactSourceConfig>) -> ArtifactPreferences {
        ArtifactPreferences {
            sources,
            ..Default::default()
        }
    }

    fn grants(host: &str, pin: &str) -> PrivateHosts {
        PrivateHosts::from([(host.to_owned(), BTreeSet::from([pin.parse().unwrap()]))])
    }

    fn ids<'a>(sources: &'a HostArtifactSources<'_>) -> Vec<&'a str> {
        sources
            .admitted
            .iter()
            .map(|admitted| admitted.source.id.as_str())
            .collect()
    }

    fn pin_rejection() -> SourceRejection {
        SourceRejection::PinnedAddresses {
            host: "repo.example.com".to_owned(),
        }
    }

    #[test]
    fn private_pins_need_an_exact_grant_for_the_endpoint_host() {
        let artifacts = preferences(vec![source("private", "10.1.0.8")]);
        for refused in [
            PrivateHosts::new(),
            grants("other.example.com", "10.1.0.8"),
            grants("repo.example.com", "10.1.0.9"),
        ] {
            let verdict = admit_sources(&artifacts, &refused);
            assert_eq!(ids(&verdict), Vec::<&str>::new());
            assert_eq!(verdict.rejected[0].reason, pin_rejection());
        }
        let granted = admit_sources(&artifacts, &grants("repo.example.com", "10.1.0.8"));
        assert_eq!(ids(&granted), ["private"]);
        assert_eq!(
            granted.admitted[0].endpoint_private_grants,
            BTreeSet::from(["10.1.0.8".parse::<IpAddr>().unwrap()])
        );
    }

    #[test]
    fn mapped_and_metadata_pins_are_refused_even_when_granted() {
        for pin in ["::ffff:8.8.8.8", "fd00:ec2::254", "169.254.169.254"] {
            let artifacts = preferences(vec![source("never", pin)]);
            let verdict = admit_sources(&artifacts, &grants("repo.example.com", pin));
            assert_eq!(ids(&verdict), Vec::<&str>::new(), "{pin}");
            assert_eq!(verdict.rejected[0].reason, pin_rejection(), "{pin}");
        }
    }

    #[test]
    fn duplicate_ids_disable_every_copy_with_one_warning() {
        let artifacts = preferences(vec![source("x", "8.8.8.8"), source("x", "8.8.4.4")]);
        let verdict = admit_sources(&artifacts, &PrivateHosts::new());
        assert_eq!(ids(&verdict), Vec::<&str>::new());
        assert_eq!(
            verdict.rejected,
            [RejectedArtifactSource {
                id: "x".to_owned(),
                reason: SourceRejection::DuplicateId,
            }]
        );
    }

    /// A config written before Depot support was removed still loads. Its Depot
    /// source is disabled by name, repository sources keep working, and their
    /// private grant is still honored from the retired table.
    #[test]
    fn leftover_depot_configuration_keeps_repository_sources_working() {
        let config: LabConfig = toml::from_str(
            r#"
[depot]
control_mode = "standalone"
public_enabled = true
read_project_id = "catalog"
[depot.private_hosts]
"repo.example.com" = ["10.1.0.8"]
[depot.public_read_binding]
endpoint = "http://127.0.0.1:4101/"
bearer_token_env = "LABBY_DEPOT_PUBLIC_TOKEN"
deployment_id = "catalog-depot"
[[depot.providers]]
id = "team"
name = "Team Depot"
endpoint = "https://depot.example.com"
enabled = true
auth_mode = "bearer"
bearer_token_env = "LABBY_DEPOT_TEAM_TOKEN"

[[artifacts.sources]]
id = "public"
kind = "depot"
endpoint = "https://depot.example.com/api/artifacts/exact"
control_plane_url = "https://depot.example.com"
pinned_addresses = ["8.8.8.8"]
bearer_token_env = "LABBY_DEPOT_PUBLIC_TOKEN"
[[artifacts.sources]]
id = "repo"
kind = "repository"
endpoint = "https://repo.example.com/api/artifacts/exact"
pinned_addresses = ["10.1.0.8"]
"#,
        )
        .unwrap();
        config.validate().unwrap();
        let verdict = admit_host_sources(&config);
        assert_eq!(ids(&verdict), ["repo"]);
        assert_eq!(
            verdict.rejected,
            [RejectedArtifactSource {
                id: "public".to_owned(),
                reason: SourceRejection::RetiredKind,
            }]
        );
    }

    #[test]
    fn an_empty_private_hosts_table_revokes_the_retired_grants() {
        let retired = "[depot.private_hosts]\n\"repo.example.com\" = [\"10.1.0.8\"]\n";
        let absent: LabConfig = toml::from_str(retired).unwrap();
        assert_eq!(private_hosts(&absent).unwrap().len(), 1);

        let cleared: LabConfig =
            toml::from_str(&format!("{retired}[artifacts.private_hosts]\n")).unwrap();
        assert_eq!(private_hosts(&cleared).unwrap().len(), 0);
        // A host config write keeps the empty table, so the revocation survives.
        let rewritten: LabConfig = toml::from_str(&toml::to_string(&cleared).unwrap()).unwrap();
        assert_eq!(private_hosts(&rewritten).unwrap().len(), 0);
    }

    #[test]
    fn invalid_private_host_policy_grants_nothing() {
        let mut config = LabConfig {
            artifacts: preferences(vec![
                source("private", "10.1.0.8"),
                source("open", "8.8.8.8"),
            ]),
            ..LabConfig::default()
        };
        config.artifacts.private_hosts = Some(grants("repo.example.com", "10.1.0.8"));
        assert_eq!(ids(&admit_host_sources(&config)), ["private", "open"]);
        config
            .artifacts
            .private_hosts
            .as_mut()
            .unwrap()
            .insert("empty.example.com".to_owned(), BTreeSet::new());
        assert!(private_hosts(&config).is_err());
        assert_eq!(ids(&admit_host_sources(&config)), ["open"]);
    }
}

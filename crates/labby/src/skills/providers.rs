//! Snapshot-backed bundled and operator-local Skill providers.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Instant;

use labby_runtime::artifacts::{LibraryOwnership, SkillVisibility};
use labby_runtime::skills::{
    SkillDiscoverRequest, SkillDiscoverResult, SkillDiscoverySource, SkillGetRequest,
    SkillGetResult, SkillProvider, SkillProviderEntry, SkillProviderError, SkillProviderFuture,
    SkillProviderId, SkillProviderKind, SkillResourceReadRequest, SkillResourceReadResult,
    ValidatedSkill, validate_skill_entry,
};

use super::local;

#[derive(Debug, Clone)]
struct SnapshotSkill {
    validated: ValidatedSkill,
    files: Arc<BTreeMap<String, Vec<u8>>>,
    unlisted: bool,
}

/// Immutable provider whose descriptor and bytes come from one verified snapshot.
#[derive(Debug, Clone)]
pub(crate) struct SnapshotSkillProvider {
    id: SkillProviderId,
    skills: BTreeMap<String, Arc<SnapshotSkill>>,
}

impl SnapshotSkillProvider {
    pub(crate) fn bundled() -> Self {
        Self::from_skills(
            SkillProviderId::new(SkillProviderKind::Bundled, "labby"),
            super::bundled_skills(),
        )
    }

    pub(crate) fn operator_local_from(
        local_skills: impl IntoIterator<Item = local::LocalSkill>,
    ) -> Self {
        Self::from_skills(
            SkillProviderId::new(SkillProviderKind::OperatorLocal, "labby-home"),
            local_skills,
        )
    }

    fn from_skills(
        id: SkillProviderId,
        skills: impl IntoIterator<Item = local::LocalSkill>,
    ) -> Self {
        let skills = skills
            .into_iter()
            .filter_map(|skill| {
                let local::LocalSkill {
                    entry,
                    files,
                    unlisted,
                } = skill;
                let validated = match validate_skill_entry(&entry) {
                    Ok(validated) => validated,
                    Err(reason) => {
                        tracing::warn!(provider = ?id.kind(), skill = %entry.uri, reason = %reason.as_str(), "skill became invalid while constructing provider snapshot");
                        return None;
                    }
                };
                Some((entry.uri, Arc::new(SnapshotSkill { validated, files, unlisted })))
            })
            .collect();
        Self { id, skills }
    }

    fn requested_skill(
        &self,
        id: &labby_runtime::skills::SkillId,
    ) -> Result<&SnapshotSkill, SkillProviderError> {
        if id.provider() != &self.id {
            return Err(SkillProviderError::WrongProvider);
        }
        let skill = self
            .skills
            .get(id.source_id())
            .ok_or(SkillProviderError::SkillNotFound)?;
        if !skill.validated_descriptor(&self.id).is_available() {
            return Err(SkillProviderError::SkillNotFound);
        }
        Ok(skill)
    }
}

impl SnapshotSkill {
    fn validated_descriptor(&self, provider: &SkillProviderId) -> SkillProviderEntry {
        SkillProviderEntry::from_validated(provider.clone(), self.validated.clone())
    }
}

/// One immutable first-party registry snapshot. Skill names are labels and
/// supporting-resource overlap is valid for nested skills; only duplicate
/// manifest identities collide within this single local origin.
#[derive(Debug, Clone)]
pub(crate) struct FirstPartySkillProviders {
    bundled: SnapshotSkillProvider,
    operator_local: SnapshotSkillProvider,
    merged: Vec<SkillProviderEntry>,
    uri_index: BTreeMap<String, Vec<usize>>,
    collision_rejections: Vec<CollisionRejection>,
    artifact_access: BTreeMap<String, Vec<ArtifactSkillAccess>>,
}

/// One skill that everyone sees.
#[derive(Debug, Clone)]
pub(crate) struct SharedSkill {
    pub(crate) name: String,
    pub(crate) description: String,
    pub(crate) uri: String,
    /// Its files by their URI, `SKILL.md` included.
    pub(crate) files: Arc<BTreeMap<String, Vec<u8>>>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ArtifactSkillAccess {
    pub(crate) ownership: LibraryOwnership,
    pub(crate) visibility: SkillVisibility,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CollisionRejection {
    pub(crate) skill: String,
    pub(crate) kind: CollisionKind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CollisionKind {
    /// A skill whose manifest URI is already owned earlier in bundled-first
    /// order (bundled, then legacy operator-local, then Artifact).
    ManifestUri,
    /// Active Artifact records from different library records (usually
    /// different owners) that mint the same name-derived manifest URI.
    ArtifactOwnerConflict,
}

impl FirstPartySkillProviders {
    fn from_providers(
        bundled: SnapshotSkillProvider,
        operator_local: SnapshotSkillProvider,
    ) -> Self {
        let (merged, collision_rejections) =
            merge_bundled_first(bundled.entries(), operator_local.entries());
        let uri_index = build_uri_index(&merged);
        Self {
            bundled,
            operator_local,
            merged,
            uri_index,
            collision_rejections,
            artifact_access: BTreeMap::new(),
        }
    }

    pub(crate) fn from_local_skills(
        local_skills: impl IntoIterator<Item = local::LocalSkill>,
    ) -> Self {
        Self::from_providers(
            SnapshotSkillProvider::bundled(),
            SnapshotSkillProvider::operator_local_from(local_skills),
        )
    }

    #[cfg(test)]
    pub(crate) fn from_artifact_skills(
        local_skills: impl IntoIterator<Item = (local::LocalSkill, ArtifactSkillAccess)>,
    ) -> Self {
        Self::from_local_skills([]).with_artifact_skills(local_skills)
    }

    /// Add active Artifact Skills after the immutable bundled and legacy operator-local snapshot.
    /// Existing Artifact entries are first removed, so repeated activation projections retain the
    /// same legacy snapshot without treating the previously active set as operator-owned input.
    pub(crate) fn with_artifact_skills(
        &self,
        local_skills: impl IntoIterator<Item = (local::LocalSkill, ArtifactSkillAccess)>,
    ) -> Self {
        // Artifact manifest URIs are minted from the skill name alone, so two
        // owners' records can claim the same URI. Pairing one record's access
        // policy with another record's bytes would let a caller authorized for
        // one owner read the other's content. Exclude every claimant of a
        // shared URI and record a collision for each, so the registry's
        // `active_skill_collision` guard refuses the projection.
        let candidates = local_skills.into_iter().collect::<Vec<_>>();
        let mut claimants = BTreeMap::<String, Vec<&ArtifactSkillAccess>>::new();
        for (skill, access) in &candidates {
            claimants
                .entry(skill.entry.uri.clone())
                .or_default()
                .push(access);
        }
        let conflicting = claimants
            .into_iter()
            .filter(|(_, owners)| owners.len() > 1)
            .map(|(uri, owners)| {
                // Library projection IDs are opaque access-runtime identifiers,
                // not identity-provider subjects, so they are safe to log and
                // tell the operator which records to rename or deactivate.
                let owners = owners
                    .iter()
                    .map(|access| {
                        format!(
                            "{}/{}",
                            access.ownership.tenant_id.as_str(),
                            access.ownership.owner_id.as_str()
                        )
                    })
                    .collect::<Vec<_>>();
                tracing::warn!(
                    skill = %uri,
                    owners = ?owners,
                    "excluding Artifact skills from different records that share one manifest URI; rename or deactivate all but one"
                );
                uri
            })
            .collect::<std::collections::BTreeSet<_>>();
        let mut access_by_manifest = BTreeMap::new();
        let mut duplicate_rejections = Vec::new();
        let mut locals = Vec::with_capacity(candidates.len());
        for (skill, access) in candidates {
            if conflicting.contains(&skill.entry.uri) {
                duplicate_rejections.push(CollisionRejection {
                    skill: skill_name(&skill.entry),
                    kind: CollisionKind::ArtifactOwnerConflict,
                });
                continue;
            }
            access_by_manifest.insert(skill.entry.uri.clone(), access);
            locals.push(skill);
        }
        let artifact = SnapshotSkillProvider::operator_local_from(locals);
        let legacy = SnapshotSkillProvider {
            id: self.operator_local.id.clone(),
            skills: self
                .operator_local
                .skills
                .iter()
                .filter(|(manifest, _)| !self.artifact_access.contains_key(*manifest))
                .map(|(manifest, skill)| (manifest.clone(), skill.clone()))
                .collect(),
        };
        let (legacy_merged, mut collision_rejections) =
            merge_bundled_first(self.bundled.entries(), legacy.entries());
        let (merged, artifact_rejections) = merge_bundled_first(legacy_merged, artifact.entries());
        collision_rejections.extend(artifact_rejections);
        collision_rejections.extend(duplicate_rejections);

        let accepted_artifacts = merged
            .iter()
            .map(|entry| entry.descriptor().id.source_id())
            .filter(|manifest| access_by_manifest.contains_key(*manifest))
            .map(str::to_owned)
            .collect::<std::collections::BTreeSet<_>>();
        let mut operator_skills = legacy.skills;
        operator_skills.extend(
            artifact
                .skills
                .into_iter()
                .filter(|(manifest, _)| accepted_artifacts.contains(manifest)),
        );
        let operator_local = SnapshotSkillProvider {
            id: legacy.id,
            skills: operator_skills,
        };
        let uri_index = build_uri_index(&merged);
        let mut providers = Self {
            bundled: self.bundled.clone(),
            operator_local,
            merged,
            uri_index,
            collision_rejections,
            artifact_access: BTreeMap::new(),
        };
        for entry in &providers.merged {
            let manifest = entry.descriptor().id.source_id();
            if let Some(access) = access_by_manifest.get(manifest) {
                for uri in bound_uris(entry) {
                    providers
                        .artifact_access
                        .entry(uri)
                        .or_default()
                        .push(access.clone());
                }
            }
        }
        providers
    }

    pub(crate) fn artifact_access(&self, uri: &str) -> Option<&[ArtifactSkillAccess]> {
        self.artifact_access.get(uri).map(Vec::as_slice)
    }

    /// Whether the skill with this manifest is found only through Code Mode.
    pub(crate) fn is_unlisted(&self, manifest: &str) -> bool {
        let skill = self.operator_local.skills.get(manifest);
        !self.bundled.skills.contains_key(manifest) && skill.is_some_and(|skill| skill.unlisted)
    }

    /// The skills that everyone who reaches Labby sees listed, with their files.
    /// Artifact skills are left out: who sees one depends on its owner.
    pub(crate) fn shared_skills(&self) -> Vec<SharedSkill> {
        let shared = self.merged.iter().filter_map(|entry| {
            let uri = entry.descriptor().id.source_id();
            if self.artifact_access.contains_key(uri) || self.is_unlisted(uri) {
                return None;
            }
            let bundled = self.bundled.skills.get(uri);
            let skill = bundled.or_else(|| self.operator_local.skills.get(uri))?;
            let field = |key: &str| {
                let value = skill.validated.entry.frontmatter.get(key)?.as_str()?;
                Some(value.to_owned())
            };
            Some(SharedSkill {
                name: field("name")?,
                description: field("description")?,
                uri: uri.to_owned(),
                files: Arc::clone(&skill.files),
            })
        });
        shared.collect()
    }

    pub(crate) fn has_artifact_skills(&self) -> bool {
        !self.artifact_access.is_empty()
    }

    /// The same bundled and directory skills without those whose manifest URI
    /// is in `excluded`. Only meaningful on a snapshot with no Artifact skills.
    pub(crate) fn without_operator_skills(
        &self,
        excluded: &std::collections::BTreeSet<String>,
    ) -> Self {
        let operator_local = SnapshotSkillProvider {
            id: self.operator_local.id.clone(),
            skills: self
                .operator_local
                .skills
                .iter()
                .filter(|(manifest, _)| !excluded.contains(*manifest))
                .map(|(manifest, skill)| (manifest.clone(), skill.clone()))
                .collect(),
        };
        Self::from_providers(self.bundled.clone(), operator_local)
    }

    /// The active Artifact skills in this snapshot, with the access policy each
    /// was admitted under, in the shape [`Self::with_artifact_skills`] takes.
    pub(crate) fn artifact_skills(&self) -> Vec<(local::LocalSkill, ArtifactSkillAccess)> {
        self.operator_local
            .skills
            .iter()
            .filter_map(|(manifest, skill)| {
                let access = self.artifact_access.get(manifest)?.first()?.clone();
                Some((
                    local::LocalSkill {
                        entry: skill.validated.entry.clone(),
                        files: Arc::clone(&skill.files),
                        unlisted: skill.unlisted,
                    },
                    access,
                ))
            })
            .collect()
    }

    pub(crate) fn discover(&self) -> &[SkillProviderEntry] {
        &self.merged
    }

    pub(crate) fn find(&self, uri: &str) -> Option<&SkillProviderEntry> {
        let indices = self.uri_index.get(uri)?;
        // A nested manifest can also be a supporting resource of its parent.
        // Exact skill identity takes precedence over supporting-file ownership.
        indices
            .iter()
            .map(|index| &self.merged[*index])
            .find(|entry| entry.descriptor().id.source_id() == uri)
            .or_else(|| indices.first().map(|index| &self.merged[*index]))
    }

    pub(crate) fn find_all(&self, uri: &str) -> Vec<&SkillProviderEntry> {
        self.uri_index
            .get(uri)
            .into_iter()
            .flatten()
            .map(|index| &self.merged[*index])
            .collect()
    }

    pub(crate) async fn read(
        &self,
        entry: &SkillProviderEntry,
        resource_id: &str,
        max_bytes: usize,
    ) -> Result<SkillResourceReadResult, SkillProviderError> {
        let provider = if entry.descriptor().id.provider() == self.bundled.id() {
            &self.bundled
        } else if entry.descriptor().id.provider() == self.operator_local.id() {
            &self.operator_local
        } else {
            return Err(SkillProviderError::WrongProvider);
        };
        provider
            .read_resource(&SkillResourceReadRequest {
                skill_id: entry.descriptor().id.clone(),
                resource_id: resource_id.to_string(),
                max_bytes,
                deadline: Default::default(),
            })
            .await
    }

    pub(crate) fn admission_totals(&self) -> (usize, usize, usize, usize) {
        let mut bytes = 0;
        let mut max_skill_bytes = 0;
        let mut resources = 0;
        for provider in [&self.bundled, &self.operator_local] {
            for skill in provider.skills.values() {
                let skill_bytes = skill.files.values().map(Vec::len).sum::<usize>();
                bytes += skill_bytes;
                max_skill_bytes = max_skill_bytes.max(skill_bytes);
                resources += skill.files.len();
            }
        }
        (self.merged.len(), bytes, max_skill_bytes, resources)
    }

    pub(crate) fn collision_rejections(&self) -> &[CollisionRejection] {
        &self.collision_rejections
    }
}

fn bound_uris(entry: &SkillProviderEntry) -> impl Iterator<Item = String> + '_ {
    let manifest = entry.descriptor().id.source_id();
    std::iter::once(manifest.to_string()).chain(
        entry
            .resources()
            .map(|resource| resource.source_id)
            .filter(move |uri| uri != manifest),
    )
}

fn build_uri_index(entries: &[SkillProviderEntry]) -> BTreeMap<String, Vec<usize>> {
    let mut index: BTreeMap<String, Vec<usize>> = BTreeMap::new();
    for (owner, entry) in entries.iter().enumerate() {
        for uri in bound_uris(entry) {
            index.entry(uri).or_default().push(owner);
        }
    }
    index
}

impl SnapshotSkillProvider {
    fn entries(&self) -> Vec<SkillProviderEntry> {
        self.skills
            .values()
            .map(|skill| skill.validated_descriptor(&self.id))
            .filter(SkillProviderEntry::is_available)
            .collect()
    }
}

fn ensure_deadline(
    started: Instant,
    timeout: std::time::Duration,
) -> Result<(), SkillProviderError> {
    if started.elapsed() >= timeout {
        Err(SkillProviderError::DeadlineExceeded)
    } else {
        Ok(())
    }
}

/// The skill's frontmatter `name`, the same label other collisions record,
/// falling back to its manifest URI.
pub(crate) fn skill_name(entry: &labby_runtime::skills::wire::SkillEntry) -> String {
    entry
        .frontmatter
        .get("name")
        .and_then(serde_json::Value::as_str)
        .map_or_else(|| entry.uri.clone(), str::to_owned)
}

fn merge_bundled_first(
    bundled: Vec<SkillProviderEntry>,
    local: Vec<SkillProviderEntry>,
) -> (Vec<SkillProviderEntry>, Vec<CollisionRejection>) {
    let mut manifest_uris = std::collections::BTreeSet::new();
    let mut merged = Vec::with_capacity(bundled.len() + local.len());
    let mut rejections = Vec::new();
    for entry in bundled.into_iter().chain(local) {
        if !entry.is_available() {
            continue;
        }
        let collision = if manifest_uris.contains(entry.descriptor().id.source_id()) {
            Some(CollisionKind::ManifestUri)
        } else {
            None
        };
        if let Some(kind) = collision {
            tracing::warn!(
                skill = %entry.descriptor().name,
                provider = ?entry.descriptor().id.provider(),
                "excluding a first-party skill that collides with bundled-first URI ownership"
            );
            rejections.push(CollisionRejection {
                skill: entry.descriptor().name.clone(),
                kind,
            });
            continue;
        }
        manifest_uris.insert(entry.descriptor().id.source_id().to_string());
        merged.push(entry);
    }
    (merged, rejections)
}

impl SkillProvider for SnapshotSkillProvider {
    fn id(&self) -> &SkillProviderId {
        &self.id
    }

    fn discover<'a>(
        &'a self,
        request: &'a SkillDiscoverRequest,
    ) -> SkillProviderFuture<'a, SkillDiscoverResult> {
        Box::pin(async move {
            let started = Instant::now();
            request.validate()?;
            let available = self
                .skills
                .values()
                .filter(|skill| skill.validated_descriptor(&self.id).is_available())
                .count();
            let skills = self
                .skills
                .values()
                .map(|skill| {
                    SkillProviderEntry::from_validated(self.id.clone(), skill.validated.clone())
                })
                .filter(SkillProviderEntry::is_available)
                .take(request.max_items)
                .collect();
            let result = SkillDiscoverResult {
                skills,
                source: SkillDiscoverySource::Cached,
                cache_age: None,
                ttl: None,
                excluded_count: 0,
                truncated: available > request.max_items,
            };
            ensure_deadline(started, request.deadline.timeout)?;
            result.validate_for(&self.id, request)?;
            Ok(result)
        })
    }

    fn get<'a>(&'a self, request: &'a SkillGetRequest) -> SkillProviderFuture<'a, SkillGetResult> {
        Box::pin(async move {
            let started = Instant::now();
            request.validate()?;
            let skill = self.requested_skill(&request.id)?;
            let result = SkillGetResult {
                skill: SkillProviderEntry::from_validated(self.id.clone(), skill.validated.clone()),
            };
            ensure_deadline(started, request.deadline.timeout)?;
            result.validate_for(&self.id, request)?;
            Ok(result)
        })
    }

    fn read_resource<'a>(
        &'a self,
        request: &'a SkillResourceReadRequest,
    ) -> SkillProviderFuture<'a, SkillResourceReadResult> {
        Box::pin(async move {
            let started = Instant::now();
            request.validate()?;
            let skill = self.requested_skill(&request.skill_id)?;
            let bytes = skill
                .files
                .get(&request.resource_id)
                .ok_or(SkillProviderError::ResourceNotFound)?;
            if bytes.len() > request.max_bytes {
                return Err(SkillProviderError::LimitExceeded {
                    what: "resource_bytes",
                    limit: request.max_bytes,
                });
            }
            let representation = if std::str::from_utf8(bytes).is_ok() {
                labby_runtime::skills::SkillResourceRepresentation::Text
            } else {
                labby_runtime::skills::SkillResourceRepresentation::Blob
            };
            let result = SkillResourceReadResult {
                skill_id: request.skill_id.clone(),
                resource_id: request.resource_id.clone(),
                bytes: bytes.clone(),
                media_type: None,
                representation,
            };
            ensure_deadline(started, request.deadline.timeout)?;
            result.validate_for(request)?;
            Ok(result)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use labby_runtime::artifacts::{
        LibraryActorId, LibraryOwnership, LibraryTenantId, SkillVisibility,
    };
    use labby_runtime::skills::wire::{SkillEntry, SkillResource};
    use labby_runtime::skills::{
        SkillAvailabilitySummary, SkillCompatibilityClassification, SkillCompatibilityItem,
        SkillProviderDeadline, SkillResourceReadRequest,
    };

    fn provider_with(name: &str, extra_uri: Option<&str>) -> SnapshotSkillProvider {
        let manifest = format!("skill://test/{name}/SKILL.md");
        let body = format!("---\nname: {name}\ndescription: test\n---\n");
        let mut resources = vec![SkillResource {
            uri: manifest.clone(),
            digest: labby_runtime::skills::ResourceDigest::of_bytes(body.as_bytes()).to_wire(),
            size: body.len() as u64,
        }];
        let mut files = BTreeMap::from([(manifest.clone(), body.into_bytes())]);
        if let Some(uri) = extra_uri {
            resources.push(SkillResource {
                uri: uri.to_string(),
                digest: labby_runtime::skills::ResourceDigest::of_bytes(b"extra").to_wire(),
                size: b"extra".len() as u64,
            });
            files.insert(uri.to_string(), b"extra".to_vec());
        }
        let entry = SkillEntry {
            uri: manifest.clone(),
            frontmatter: labby_runtime::skills::parse_skill_md_frontmatter(&format!(
                "---\nname: {name}\ndescription: test\n---\n"
            ))
            .unwrap(),
            resources: Some(resources),
            meta: None,
        };
        let validated = validate_skill_entry(&entry).unwrap();
        SnapshotSkillProvider {
            id: SkillProviderId::new(SkillProviderKind::Bundled, "test"),
            skills: BTreeMap::from([(
                manifest,
                Arc::new(SnapshotSkill {
                    unlisted: false,
                    validated,
                    files: Arc::new(files),
                }),
            )]),
        }
    }

    fn local_skill(name: &str, namespace: &str, marker: &str) -> local::LocalSkill {
        let manifest = format!("skill://labby/{namespace}/{name}/SKILL.md");
        let body = format!("---\nname: {name}\ndescription: {marker}\n---\n{marker}\n");
        local::LocalSkill {
            unlisted: false,
            entry: SkillEntry {
                uri: manifest.clone(),
                frontmatter: labby_runtime::skills::parse_skill_md_frontmatter(&body).unwrap(),
                resources: Some(vec![SkillResource {
                    uri: manifest.clone(),
                    digest: labby_runtime::skills::ResourceDigest::of_bytes(body.as_bytes())
                        .to_wire(),
                    size: body.len() as u64,
                }]),
                meta: None,
            },
            files: Arc::new(BTreeMap::from([(manifest, body.into_bytes())])),
        }
    }

    fn artifact_access() -> ArtifactSkillAccess {
        ArtifactSkillAccess {
            ownership: LibraryOwnership::canonical(
                LibraryTenantId::from_canonical_projection("tenant-a").unwrap(),
                LibraryActorId::from_canonical_projection("owner-a").unwrap(),
            ),
            visibility: SkillVisibility::Tenant,
        }
    }

    #[test]
    fn successive_artifact_generations_share_the_cached_file_map() {
        let skill = local_skill("shared-bytes", "artifact", "shared");
        let manifest = skill.entry.uri.clone();
        let files = Arc::clone(&skill.files);
        let first =
            FirstPartySkillProviders::from_artifact_skills([(skill.clone(), artifact_access())]);
        let next = first.with_artifact_skills([(skill, artifact_access())]);
        for generation in [&first, &next] {
            assert!(Arc::ptr_eq(
                &generation.operator_local.skills[&manifest].files,
                &files
            ));
        }
    }

    #[test]
    fn bundled_then_legacy_then_artifact_precedence_preserves_every_winner() {
        let legacy = local_skill("legacy-only", "operator", "legacy bytes");
        let legacy_collision = local_skill("shared-name", "operator", "legacy winner");
        let base =
            FirstPartySkillProviders::from_local_skills([legacy.clone(), legacy_collision.clone()]);
        let artifact_only = local_skill("artifact-only", "artifact", "artifact bytes");
        let artifact_legacy_collision =
            local_skill("shared-name", "aaa-artifact", "artifact loser");
        let artifact_bundled_collision = local_skill("using-labby", "artifact", "bundled loser");

        let projected = base.with_artifact_skills([
            (artifact_only.clone(), artifact_access()),
            (artifact_legacy_collision, artifact_access()),
            (artifact_bundled_collision, artifact_access()),
        ]);

        assert!(projected.find(&legacy.entry.uri).is_some());
        assert!(projected.find(&legacy_collision.entry.uri).is_some());
        assert!(projected.find(&artifact_only.entry.uri).is_some());
        assert!(projected.artifact_access(&legacy.entry.uri).is_none());
        assert!(
            projected
                .artifact_access(&artifact_only.entry.uri)
                .is_some()
        );
        assert_eq!(
            projected
                .collision_rejections()
                .iter()
                .filter(|rejection| rejection.kind == CollisionKind::ManifestUri)
                .count(),
            0
        );
        assert_eq!(
            projected
                .find(&legacy_collision.entry.uri)
                .unwrap()
                .descriptor()
                .name,
            "shared-name"
        );

        let replacement = local_skill("artifact-next", "artifact", "next activation");
        let reprojected =
            projected.with_artifact_skills([(replacement.clone(), artifact_access())]);
        assert!(reprojected.find(&legacy.entry.uri).is_some());
        assert!(reprojected.find(&legacy_collision.entry.uri).is_some());
        assert!(reprojected.find(&artifact_only.entry.uri).is_none());
        assert!(reprojected.find(&replacement.entry.uri).is_some());
        assert!(reprojected.artifact_access(&legacy.entry.uri).is_none());
        assert!(
            reprojected
                .artifact_access(&replacement.entry.uri)
                .is_some()
        );
    }

    #[tokio::test]
    async fn bundled_provider_discovers_metadata_then_reads_manifest_bytes() {
        let provider = SnapshotSkillProvider::bundled();
        let listing = provider
            .discover(&SkillDiscoverRequest::default())
            .await
            .unwrap();
        let descriptor = listing
            .skills
            .iter()
            .find(|skill| skill.descriptor().name == "using-labby")
            .unwrap();
        assert!(
            !descriptor
                .descriptor()
                .provider_metadata
                .contains_key("instructions")
        );
        let request = SkillResourceReadRequest {
            skill_id: descriptor.descriptor().id.clone(),
            resource_id: descriptor.descriptor().id.source_id().to_string(),
            max_bytes: 1024 * 1024,
            deadline: SkillProviderDeadline::default(),
        };
        let read = provider.read_resource(&request).await.unwrap();
        assert!(
            std::str::from_utf8(&read.bytes)
                .unwrap()
                .contains("name: using-labby")
        );
    }

    #[tokio::test]
    async fn exact_operations_reject_wrong_provider_missing_skill_and_unmanifested_resource() {
        let provider = provider_with("one", None);
        let entry = provider.entries().pop().unwrap();
        let wrong = labby_runtime::skills::SkillId::new(
            SkillProviderId::new(SkillProviderKind::Bundled, "other"),
            entry.descriptor().id.source_id().to_string(),
        );
        assert_eq!(
            provider
                .get(&SkillGetRequest {
                    id: wrong,
                    deadline: Default::default()
                })
                .await
                .unwrap_err(),
            SkillProviderError::WrongProvider
        );
        let missing = labby_runtime::skills::SkillId::new(
            provider.id().clone(),
            "skill://test/missing/SKILL.md",
        );
        assert_eq!(
            provider
                .get(&SkillGetRequest {
                    id: missing,
                    deadline: Default::default()
                })
                .await
                .unwrap_err(),
            SkillProviderError::SkillNotFound
        );
        let read = SkillResourceReadRequest {
            skill_id: entry.descriptor().id.clone(),
            resource_id: "skill://test/one/not-manifested.md".to_string(),
            max_bytes: 64,
            deadline: Default::default(),
        };
        assert_eq!(
            provider.read_resource(&read).await.unwrap_err(),
            SkillProviderError::ResourceNotFound
        );
    }

    #[tokio::test]
    async fn discovery_truncates_at_max_items_and_reads_reject_small_byte_budget() {
        let mut provider = provider_with("one", None);
        let second = provider_with("two", None);
        provider.skills.extend(second.skills);
        let request = SkillDiscoverRequest {
            max_items: 1,
            ..SkillDiscoverRequest::default()
        };
        let result = provider.discover(&request).await.unwrap();
        assert_eq!(result.skills.len(), 1);
        assert!(result.truncated);
        let entry = &result.skills[0];
        let read = SkillResourceReadRequest {
            skill_id: entry.descriptor().id.clone(),
            resource_id: entry.descriptor().id.source_id().to_string(),
            max_bytes: 1,
            deadline: Default::default(),
        };
        assert!(matches!(
            provider.read_resource(&read).await,
            Err(SkillProviderError::LimitExceeded {
                what: "resource_bytes",
                limit: 1
            })
        ));
    }

    #[test]
    fn bundled_and_operator_ids_keep_equal_source_ids_distinct() {
        let source = "skill://labby/shared/SKILL.md";
        let bundled = labby_runtime::skills::SkillId::new(
            SkillProviderId::new(SkillProviderKind::Bundled, "labby"),
            source,
        );
        let local = labby_runtime::skills::SkillId::new(
            SkillProviderId::new(SkillProviderKind::OperatorLocal, "labby-home"),
            source,
        );
        assert_ne!(bundled, local);
    }

    #[tokio::test]
    async fn same_names_survive_while_duplicate_manifest_uris_are_rejected() {
        let provider = SnapshotSkillProvider::bundled();
        let bundled = provider
            .discover(&SkillDiscoverRequest::default())
            .await
            .unwrap()
            .skills
            .into_iter()
            .next()
            .unwrap();
        let mut same_name_entry = bundled.validated().entry.clone();
        same_name_entry.uri = format!(
            "skill://labby/operator/{}/SKILL.md",
            bundled.descriptor().name
        );
        let bundled_prefix = format!("skill://labby/{}/", bundled.descriptor().name);
        let operator_prefix = format!("skill://labby/operator/{}/", bundled.descriptor().name);
        for resource in same_name_entry.resources.as_mut().unwrap() {
            resource.uri = resource.uri.replace(&bundled_prefix, &operator_prefix);
        }
        let same_name = SkillProviderEntry::from_validated(
            SkillProviderId::new(SkillProviderKind::OperatorLocal, "labby-home"),
            validate_skill_entry(&same_name_entry).unwrap(),
        );
        let same_uri = SkillProviderEntry::from_validated(
            SkillProviderId::new(SkillProviderKind::OperatorLocal, "labby-home"),
            bundled.validated().clone(),
        );

        let (merged, rejections) =
            merge_bundled_first(vec![bundled.clone()], vec![same_name, same_uri]);
        assert_eq!(merged.len(), 2);
        assert_eq!(rejections.len(), 1);
        assert_eq!(rejections[0].kind, CollisionKind::ManifestUri);
    }

    #[test]
    fn same_named_artifact_remains_distinct_and_keeps_its_visibility() {
        let manifest = "skill://labby/operator/using-labby/SKILL.md";
        let body = "---\nname: using-labby\ndescription: collision\n---\n";
        let local = local::LocalSkill {
            unlisted: false,
            entry: SkillEntry {
                uri: manifest.to_owned(),
                frontmatter: labby_runtime::skills::parse_skill_md_frontmatter(body).unwrap(),
                resources: Some(vec![SkillResource {
                    uri: manifest.to_owned(),
                    digest: labby_runtime::skills::ResourceDigest::of_bytes(body.as_bytes())
                        .to_wire(),
                    size: body.len() as u64,
                }]),
                meta: None,
            },
            files: Arc::new(BTreeMap::from([(
                manifest.to_owned(),
                body.as_bytes().to_vec(),
            )])),
        };
        let access = ArtifactSkillAccess {
            ownership: LibraryOwnership::canonical(
                LibraryTenantId::from_canonical_projection("tenant-a").unwrap(),
                LibraryActorId::from_canonical_projection("owner").unwrap(),
            ),
            visibility: SkillVisibility::Private,
        };
        let providers = FirstPartySkillProviders::from_artifact_skills([(local, access)]);

        assert!(providers.artifact_access(manifest).is_some());
        assert!(
            providers
                .artifact_access("skill://labby/using-labby/SKILL.md")
                .is_none()
        );
        assert_eq!(
            providers.collision_rejections(),
            Vec::<CollisionRejection>::new()
        );
    }

    #[test]
    fn same_named_artifact_skills_from_different_owners_collide_instead_of_merging() {
        let manifest = "skill://labby/notes/SKILL.md";
        let record = |description: &str, actor: &str, visibility: SkillVisibility| {
            let body = format!("---\nname: notes\ndescription: {description}\n---\n");
            let local = local::LocalSkill {
                unlisted: false,
                entry: SkillEntry {
                    uri: manifest.to_owned(),
                    frontmatter: labby_runtime::skills::parse_skill_md_frontmatter(&body).unwrap(),
                    resources: Some(vec![SkillResource {
                        uri: manifest.to_owned(),
                        digest: labby_runtime::skills::ResourceDigest::of_bytes(body.as_bytes())
                            .to_wire(),
                        size: body.len() as u64,
                    }]),
                    meta: None,
                },
                files: Arc::new(BTreeMap::from([(manifest.to_owned(), body.into_bytes())])),
            };
            let access = ArtifactSkillAccess {
                ownership: LibraryOwnership::canonical(
                    LibraryTenantId::from_canonical_projection("tenant-a").unwrap(),
                    LibraryActorId::from_canonical_projection(actor).unwrap(),
                ),
                visibility,
            };
            (local, access)
        };
        // Both input orders: neither record's access may gate the other's bytes.
        for swap in [false, true] {
            let mut records = vec![
                record("shared victim", "victim", SkillVisibility::Tenant),
                record("private attacker", "attacker", SkillVisibility::Private),
            ];
            if swap {
                records.reverse();
            }
            let providers = FirstPartySkillProviders::from_artifact_skills(records);
            assert_eq!(providers.collision_rejections().len(), 2);
            assert!(providers.collision_rejections().iter().all(|rejection| {
                rejection.kind == CollisionKind::ArtifactOwnerConflict && rejection.skill == "notes"
            }));
            assert!(providers.artifact_access(manifest).is_none());
            assert!(providers.find(manifest).is_none());
        }
    }

    #[test]
    fn nested_manifest_lookup_prefers_its_own_skill_over_parent_resource() {
        let child_uri = "skill://test/first/second/SKILL.md";
        let parent = provider_with("first", Some(child_uri));
        let mut child = provider_with("second", None);
        let (_, mut skill) = child.skills.pop_first().unwrap();
        let snapshot = Arc::make_mut(&mut skill);
        let old_uri = snapshot.validated.entry.uri.clone();
        snapshot.validated.entry.uri = child_uri.to_string();
        snapshot.validated.entry.resources.as_mut().unwrap()[0].uri = child_uri.to_string();
        let files = Arc::make_mut(&mut snapshot.files);
        let bytes = files.remove(&old_uri).unwrap();
        files.insert(child_uri.to_string(), bytes);
        child.skills.insert(child_uri.to_string(), skill);
        let providers = FirstPartySkillProviders::from_providers(parent, child);

        assert_eq!(providers.find_all(child_uri).len(), 2);
        assert_eq!(
            providers
                .find(child_uri)
                .unwrap()
                .descriptor()
                .id
                .source_id(),
            child_uri,
            "skills/get must resolve the nested root even when its parent owns the same resource"
        );
    }

    #[test]
    fn nested_auxiliary_resource_overlap_keeps_both_owners() {
        let shared = "skill://test/first/second/notes.md";
        let first = provider_with("first", Some(shared))
            .entries()
            .pop()
            .unwrap();
        let mut second_wire = provider_with("second", Some("skill://test/second/notes.md"))
            .entries()
            .pop()
            .unwrap()
            .into_validated()
            .entry;
        second_wire.uri = "skill://test/first/second/SKILL.md".to_string();
        for resource in second_wire.resources.as_mut().unwrap() {
            resource.uri = resource
                .uri
                .replace("skill://test/second/", "skill://test/first/second/");
        }
        let second = SkillProviderEntry::from_validated(
            SkillProviderId::new(SkillProviderKind::OperatorLocal, "local"),
            validate_skill_entry(&second_wire).unwrap(),
        );
        let (merged, rejections) = merge_bundled_first(vec![first.clone()], vec![second]);
        assert_eq!(merged.len(), 2);
        assert_eq!(rejections, Vec::<CollisionRejection>::new());
    }

    #[test]
    fn first_party_projection_is_immutable_after_startup_snapshot() {
        let bundled = provider_with("first", None);
        let local = SnapshotSkillProvider {
            id: SkillProviderId::new(SkillProviderKind::OperatorLocal, "local"),
            skills: BTreeMap::new(),
        };
        let mut snapshot = FirstPartySkillProviders::from_providers(bundled, local);
        let before = snapshot.discover().to_vec();
        snapshot
            .operator_local
            .skills
            .extend(provider_with("late", None).skills);
        assert_eq!(snapshot.discover(), before);
        assert!(snapshot.find("skill://test/late/SKILL.md").is_none());
    }

    #[tokio::test]
    async fn blocked_entries_are_not_offered() {
        let provider = SnapshotSkillProvider::bundled();
        let blocked = provider
            .discover(&SkillDiscoverRequest::default())
            .await
            .unwrap()
            .skills
            .into_iter()
            .next()
            .unwrap();
        let blocked = blocked.with_availability(SkillAvailabilitySummary::from_items([
            SkillCompatibilityItem::new(
                "runtime",
                SkillCompatibilityClassification::DependencyUnavailable,
            ),
        ]));

        assert_eq!(
            merge_bundled_first(Vec::new(), vec![blocked]).0,
            Vec::<SkillProviderEntry>::new()
        );
    }
}

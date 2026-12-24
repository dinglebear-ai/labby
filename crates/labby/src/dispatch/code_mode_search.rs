//! Product-owned, query-driven artifact discovery for Code Mode.

use std::collections::BTreeSet;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::LazyLock;

use labby_codemode::{
    ArtifactSearchResult, CatalogDescriptor, CodeModeCaller, CodeModeCatalogKind, CodeModeSurface,
    ToolScope,
};
use labby_gateway::gateway::code_mode::CodeModeArtifactSearchProvider;
use labby_runtime::artifacts::{ArtifactStore, PublicationState, Visibility};
use labby_runtime::error::ToolError;
use labby_runtime::gateway_config::{CodeModeSearchConfig, CodeModeSearchSource};
use serde_json::Value;

use crate::skills::facade::{code_mode_caller_skill_context, search_visible_skills_bounded};

// One sentinel beyond the public 50-result limit lets Code Mode report
// truncation when a queried source has more matches than the caller requested.
const MAX_SEARCH_RESULTS: usize = 51;

// One stalled Skill upstream or a slow store scan must not hold a query open:
// matches already found are returned and the source is reported incomplete.
const SEARCH_DEADLINE: std::time::Duration = std::time::Duration::from_secs(2);
static PERSONAL_ARTIFACT_SCAN_SLOTS: LazyLock<Arc<tokio::sync::Semaphore>> =
    LazyLock::new(|| Arc::new(tokio::sync::Semaphore::new(2)));

pub(crate) struct ProductCodeModeArtifactSearchProvider {
    artifacts: Arc<ArtifactStore>,
}

impl ProductCodeModeArtifactSearchProvider {
    pub(crate) fn production() -> Result<Self, ToolError> {
        let artifacts =
            ArtifactStore::new(labby_runtime::lab_home().join("artifacts")).map_err(|error| {
                ToolError::Sdk {
                    sdk_kind: "storage_error".into(),
                    message: format!("open canonical Artifact store: {error}"),
                }
            })?;
        Ok(Self {
            artifacts: Arc::new(artifacts),
        })
    }

    fn personal_skill_context(
        caller: &CodeModeCaller,
        scope: &ToolScope,
    ) -> Option<crate::skills::facade::SkillRegistryContext> {
        let context = code_mode_caller_skill_context(caller, scope);
        context.map(|context| context.narrowed_to_upstreams(scope.allowed_namespaces()))
    }

    async fn personal_skills_with_progress(
        &self,
        query: &str,
        limit: usize,
        caller: &CodeModeCaller,
        scope: &ToolScope,
        progress: Option<&std::sync::Mutex<Option<ArtifactSearchResult>>>,
    ) -> Result<ArtifactSearchResult, ToolError> {
        let Some(context) = Self::personal_skill_context(caller, scope) else {
            return Ok(ArtifactSearchResult::default());
        };
        let listing = search_visible_skills_bounded(&context, query, limit, |listing| {
            if let Some(progress) = progress {
                *progress
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner) =
                    Some(Self::project_skill_listing(listing, limit));
            }
        })
        .await;
        Ok(Self::project_skill_listing(listing, limit))
    }

    fn project_skill_listing(
        listing: labby_runtime::skills::SkillsListResult,
        limit: usize,
    ) -> ArtifactSearchResult {
        let incomplete = listing.meta.as_ref().is_some_and(|meta| {
            meta.contains_key("unreachableUpstreams")
                || meta.contains_key("truncated")
                || meta.contains_key("incompleteSearchUpstreams")
        });
        ArtifactSearchResult {
            entries: listing
                .skills
                .into_iter()
                .take(limit)
                .map(|entry| {
                    let name = entry.frontmatter_str("name").unwrap_or(&entry.uri);
                    let description = entry.frontmatter_str("description").unwrap_or_default();
                    let namespace = entry.origin().unwrap_or_else(|| "labby".into());
                    let mut tags = frontmatter_tags(&entry.frontmatter);
                    tags.push(format!("uri:{}", entry.uri));
                    CatalogDescriptor::metadata(
                        CodeModeCatalogKind::Skill,
                        &namespace,
                        &format!("skill::{}", entry.uri),
                        name,
                        description,
                        tags,
                    )
                })
                .collect(),
            incomplete_sources: if incomplete {
                vec!["personal_labby".to_owned()]
            } else {
                Vec::new()
            },
        }
    }

    fn personal_artifacts(
        artifacts: &ArtifactStore,
        query: &str,
        limit: usize,
        kinds: &[CodeModeCatalogKind],
        caller: &CodeModeCaller,
    ) -> Result<Vec<CatalogDescriptor>, ToolError> {
        let requested_kinds = kinds
            .iter()
            .copied()
            .filter(is_local_artifact_kind)
            .collect::<Vec<_>>();
        if requested_kinds.is_empty() {
            return Ok(Vec::new());
        }
        let records = artifacts.list_records().map_err(|error| ToolError::Sdk {
            sdk_kind: "storage_error".into(),
            message: format!("list personal artifacts: {error}"),
        })?;
        // Skill Library records are owner-scoped: the personal Skill source
        // serves them through `permits_skill_library_record`. A scoped
        // `lab:admin` token is not a durable platform administrator, so it must
        // not enumerate other owners' or tenants' private records here. Only a
        // trusted local operator sees the raw store.
        let trusted_local = matches!(caller.without_authority(), CodeModeCaller::TrustedLocal);
        let library_record_ids = if trusted_local {
            BTreeSet::new()
        } else {
            artifacts
                .library_snapshot()
                .map_err(|error| ToolError::Sdk {
                    sdk_kind: "storage_error".into(),
                    message: format!("read Skill Library state: {error}"),
                })?
                .records
                .into_keys()
                .collect()
        };
        let mut buckets = vec![Vec::new(); requested_kinds.len()];
        let normalized_query = query.trim().to_ascii_lowercase();
        for record in records {
            if library_record_ids.contains(&record.descriptor.id) {
                continue;
            }
            if !caller.is_admin()
                && (record.publication.state != PublicationState::Published
                    || record.publication.visibility != Visibility::Public)
            {
                continue;
            }
            let Some(position) = local_kind(&record.descriptor.kind).and_then(|kind| {
                requested_kinds
                    .iter()
                    .position(|requested| *requested == kind)
            }) else {
                continue;
            };
            let descriptor = &record.descriptor;
            if !descriptor_matches(descriptor, &normalized_query) {
                continue;
            }
            buckets[position].push(CatalogDescriptor::metadata(
                requested_kinds[position],
                &descriptor.namespace,
                &format!("labby::{}", descriptor.id),
                &descriptor.name,
                descriptor.description.as_deref().unwrap_or_default(),
                descriptor.tags.clone(),
            ));
        }
        Ok(fair_merge(buckets, limit))
    }

    #[cfg(test)]
    async fn personal_skills(
        &self,
        query: &str,
        limit: usize,
        caller: &CodeModeCaller,
        scope: &ToolScope,
    ) -> Result<ArtifactSearchResult, ToolError> {
        self.personal_skills_with_progress(query, limit, caller, scope, None)
            .await
    }
}

impl CodeModeArtifactSearchProvider for ProductCodeModeArtifactSearchProvider {
    fn search<'a>(
        &'a self,
        query: &'a str,
        limit: usize,
        kinds: &'a [CodeModeCatalogKind],
        config: &'a CodeModeSearchConfig,
        caller: &'a CodeModeCaller,
        surface: CodeModeSurface,
        scope: &'a ToolScope,
    ) -> Pin<Box<dyn Future<Output = Result<ArtifactSearchResult, ToolError>> + Send + 'a>> {
        Box::pin(async move {
            let limit = limit.clamp(1, MAX_SEARCH_RESULTS);
            // Keep ready snapshot matches even when the federated source exhausts
            // its grace period. The shared projection retains caller visibility.
            let ready_skills = if config
                .sources
                .contains(&CodeModeSearchSource::PersonalLabby)
                && kinds.contains(&CodeModeCatalogKind::Skill)
            {
                Self::personal_skill_context(caller, scope)
                    .map(|context| {
                        Self::project_skill_listing(
                            crate::skills::facade::search_first_party_skills(
                                &context, query, limit,
                            ),
                            limit,
                        )
                        .entries
                    })
                    .unwrap_or_default()
            } else {
                Vec::new()
            };
            // Request-local progress never escapes the captured caller context.
            let skill_progress = std::sync::Mutex::new(None);
            let search_personal_skills = async {
                if !config
                    .sources
                    .contains(&CodeModeSearchSource::PersonalLabby)
                    || !kinds.contains(&CodeModeCatalogKind::Skill)
                {
                    return Ok(None);
                }
                let started = std::time::Instant::now();
                let result = self
                    .personal_skills_with_progress(
                        query,
                        limit,
                        caller,
                        scope,
                        Some(&skill_progress),
                    )
                    .await;
                tracing::debug!(
                    surface = surface.tag(),
                    source = "personal_labby_skills",
                    elapsed_ms = started.elapsed().as_millis(),
                    result_count = result.as_ref().map_or(0, |value| value.entries.len()),
                    failed = result.is_err(),
                    "Code Mode artifact source search finished"
                );
                result.map(Some)
            };
            let search_personal_artifacts = async {
                if !config
                    .sources
                    .contains(&CodeModeSearchSource::PersonalLabby)
                    || !kinds.iter().any(is_local_artifact_kind)
                {
                    return Ok(None);
                }
                let started = std::time::Instant::now();
                let result: Result<ArtifactSearchResult, ToolError> = async {
                    let artifacts = Arc::clone(&self.artifacts);
                    let artifact_query = query.to_owned();
                    let artifact_kinds = kinds.to_vec();
                    let artifact_caller = caller.clone();
                    let scan_permit = Arc::clone(&PERSONAL_ARTIFACT_SCAN_SLOTS)
                        .acquire_owned()
                        .await
                        .map_err(|error| {
                            search_error(
                                "capacity",
                                &format!("personal Artifact search unavailable: {error}"),
                            )
                        })?;
                    let artifact_result = tokio::task::spawn_blocking(move || {
                        let _permit = scan_permit;
                        Self::personal_artifacts(
                            &artifacts,
                            &artifact_query,
                            limit,
                            &artifact_kinds,
                            &artifact_caller,
                        )
                    })
                    .await
                    .map_err(|error| {
                        search_error(
                            "storage_error",
                            &format!("personal Artifact search worker failed: {error}"),
                        )
                    })
                    .and_then(std::convert::identity)?;
                    Ok(ArtifactSearchResult {
                        entries: artifact_result,
                        incomplete_sources: Vec::new(),
                    })
                }
                .await;
                tracing::debug!(
                    surface = surface.tag(),
                    source = "personal_labby_artifacts",
                    elapsed_ms = started.elapsed().as_millis(),
                    result_count = result.as_ref().map_or(0, |value| value.entries.len()),
                    failed = result.is_err(),
                    "Code Mode artifact source search finished"
                );
                result.map(Some)
            };
            let (personal_skills, personal_artifacts) = tokio::join!(
                before_deadline("Skill", search_personal_skills),
                before_deadline("Artifact", search_personal_artifacts),
            );
            let mut personal_buckets = Vec::new();
            if !ready_skills.is_empty() {
                personal_buckets.push(ready_skills);
            }
            if personal_skills.is_err()
                && let Some(ready) = skill_progress
                    .into_inner()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                && !ready.entries.is_empty()
            {
                personal_buckets.push(ready.entries);
            }
            let mut incomplete_sources = Vec::new();
            let mut failures = Vec::new();
            match personal_skills {
                Ok(Some(result)) => {
                    personal_buckets.push(result.entries);
                    incomplete_sources.extend(result.incomplete_sources);
                }
                Ok(None) => {}
                Err(error) => {
                    tracing::warn!(surface = surface.tag(), source = "personal_labby", error = %error, "Code Mode artifact source search degraded");
                    failures.push(error);
                    incomplete_sources.push("personal_labby".to_owned());
                }
            }
            match personal_artifacts {
                Ok(Some(result)) => {
                    personal_buckets.push(result.entries);
                    incomplete_sources.extend(result.incomplete_sources);
                }
                Ok(None) => {}
                Err(error) => {
                    tracing::warn!(surface = surface.tag(), source = "personal_labby_artifacts", error = %error, "Code Mode personal Artifact store search degraded");
                    failures.push(error);
                    incomplete_sources.push("personal_labby".to_owned());
                }
            }
            if personal_buckets.is_empty() && !incomplete_sources.is_empty() {
                return Err(aggregate_search_errors(
                    "all configured artifact search sources failed",
                    failures,
                ));
            }
            incomplete_sources.sort();
            incomplete_sources.dedup();
            Ok(ArtifactSearchResult {
                entries: fair_merge(personal_buckets, limit),
                incomplete_sources,
            })
        })
    }
}

async fn before_deadline(
    label: &str,
    search: impl Future<Output = Result<Option<ArtifactSearchResult>, ToolError>>,
) -> Result<Option<ArtifactSearchResult>, ToolError> {
    tokio::time::timeout(SEARCH_DEADLINE, search)
        .await
        .unwrap_or_else(|_| {
            Err(search_error(
                "timeout",
                &format!("personal {label} search exceeded its deadline"),
            ))
        })
}

fn search_error(kind: &str, message: &str) -> ToolError {
    ToolError::Sdk {
        sdk_kind: kind.into(),
        message: message.into(),
    }
}

fn aggregate_search_errors(message: &str, errors: Vec<ToolError>) -> ToolError {
    let kind = errors
        .first()
        .filter(|first| errors.iter().all(|error| error.kind() == first.kind()))
        .map_or("upstream_error", ToolError::kind)
        .to_owned();
    ToolError::contract(
        kind,
        message,
        serde_json::Map::from_iter([("causes".into(), serde_json::json!(errors))]),
        None,
        None,
        None,
    )
}

fn fair_merge(mut buckets: Vec<Vec<CatalogDescriptor>>, limit: usize) -> Vec<CatalogDescriptor> {
    let mut positions = vec![0; buckets.len()];
    let mut seen = BTreeSet::new();
    let mut merged = Vec::new();
    while merged.len() < limit {
        let mut advanced = false;
        for (bucket, position) in buckets.iter_mut().zip(&mut positions) {
            while let Some(item) = bucket.get(*position).cloned() {
                *position += 1;
                if seen.insert(item.id.clone()) {
                    merged.push(item);
                    advanced = true;
                    break;
                }
            }
            if merged.len() == limit {
                break;
            }
        }
        if !advanced {
            break;
        }
    }
    merged
}

fn is_local_artifact_kind(kind: &CodeModeCatalogKind) -> bool {
    matches!(
        kind,
        CodeModeCatalogKind::Skill
            | CodeModeCatalogKind::Command
            | CodeModeCatalogKind::Prompt
            | CodeModeCatalogKind::Subagent
    )
}

fn local_kind(kind: &str) -> Option<CodeModeCatalogKind> {
    match kind {
        "skill" => Some(CodeModeCatalogKind::Skill),
        "command" => Some(CodeModeCatalogKind::Command),
        "prompt" => Some(CodeModeCatalogKind::Prompt),
        "agent" | "agent-definition" | "agent-runtime" => Some(CodeModeCatalogKind::Subagent),
        _ => None,
    }
}

fn frontmatter_tags(frontmatter: &serde_json::Map<String, Value>) -> Vec<String> {
    match frontmatter.get("tags") {
        Some(Value::Array(values)) => values
            .iter()
            .filter_map(Value::as_str)
            .map(str::to_owned)
            .collect(),
        Some(Value::String(value)) => value
            .split(',')
            .map(str::trim)
            .filter(|tag| !tag.is_empty())
            .map(str::to_owned)
            .collect(),
        _ => Vec::new(),
    }
}

fn descriptor_matches(
    descriptor: &labby_runtime::artifacts::ArtifactDescriptor,
    normalized_query: &str,
) -> bool {
    normalized_query.is_empty()
        || descriptor
            .name
            .to_ascii_lowercase()
            .contains(normalized_query)
        || descriptor
            .namespace
            .to_ascii_lowercase()
            .contains(normalized_query)
        || descriptor
            .title
            .as_deref()
            .is_some_and(|value| value.to_ascii_lowercase().contains(normalized_query))
        || descriptor
            .description
            .as_deref()
            .is_some_and(|value| value.to_ascii_lowercase().contains(normalized_query))
        || descriptor
            .tags
            .iter()
            .any(|value| value.to_ascii_lowercase().contains(normalized_query))
}

#[cfg(test)]
mod tests {
    use super::*;
    use labby_codemode::CodeModeCallerCapabilities;

    #[tokio::test]
    #[cfg(feature = "proxy-testkit")]
    async fn personal_skill_search_keeps_first_party_hits_when_other_upstream_fails() {
        use crate::skills::aggregate::ToolAccess;
        use crate::skills::facade::{
            SkillCallerScope, SkillRegistryContext, register_code_mode_skill_context,
        };
        use labby_gateway::gateway::manager::{GatewayManager, GatewayRuntimeHandle};
        use labby_runtime::gateway_config::{GatewayConfig, UpstreamConfig};

        let temp = tempfile::tempdir().unwrap();
        let gateway = Arc::new(GatewayManager::new(
            temp.path().join("config.toml"),
            GatewayRuntimeHandle::default(),
        ));
        let upstream: UpstreamConfig = serde_json::from_value(serde_json::json!({
            "name": "other-skills", "url": "http://127.0.0.1:49999/mcp", "proxy_skills": true
        }))
        .unwrap();
        gateway
            .seed_config_unchecked_for_tests(GatewayConfig {
                upstream: vec![upstream],
                ..GatewayConfig::default()
            })
            .await;
        let guard = register_code_mode_skill_context(SkillRegistryContext::with_manager(
            gateway,
            SkillCallerScope::root(Some("reader".into()), ToolAccess::CodeModeOnly),
        ));
        let caller = CodeModeCaller::Scoped {
            host_context: labby_codemode::CodeModeHostContext {
                skill_context_token: Some(guard.token().to_owned()),
                ..Default::default()
            },

            capabilities: CodeModeCallerCapabilities {
                can_read: true,
                can_execute: true,
                ..Default::default()
            },
            sub: Some("reader".into()),
        };
        let provider = ProductCodeModeArtifactSearchProvider {
            artifacts: Arc::new(ArtifactStore::new(temp.path().join("artifacts")).unwrap()),
        };
        let hits = provider
            .personal_skills("using-labby", 5, &caller, &ToolScope::default())
            .await
            .unwrap();
        assert!(hits.entries.iter().any(|hit| hit.name == "using-labby"));
        assert_eq!(hits.incomplete_sources, ["personal_labby"]);
    }

    #[tokio::test]
    #[cfg(feature = "proxy-testkit")]
    async fn ready_first_party_skill_survives_stalled_proxy_source() {
        use crate::skills::aggregate::ToolAccess;
        use crate::skills::facade::{
            SkillCallerScope, SkillRegistryContext, register_code_mode_skill_context,
        };
        use labby_gateway::gateway::manager::{GatewayManager, GatewayRuntimeHandle};
        use labby_gateway::upstream::pool::UpstreamPool;
        use labby_runtime::gateway_config::{GatewayConfig, UpstreamConfig};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let runtime = GatewayRuntimeHandle::default();
        runtime.swap(Some(Arc::new(UpstreamPool::new()))).await;
        let temp = tempfile::tempdir().unwrap();
        let manager = Arc::new(GatewayManager::new(
            temp.path().join("config.toml"),
            runtime,
        ));
        let upstream: UpstreamConfig = serde_json::from_value(serde_json::json!({
            "name":"stalled", "url":format!("http://{address}/mcp"), "proxy_skills":true
        }))
        .unwrap();
        manager
            .seed_config_unchecked_for_tests(GatewayConfig {
                upstream: vec![upstream],
                ..Default::default()
            })
            .await;
        let guard = register_code_mode_skill_context(SkillRegistryContext::with_manager(
            manager,
            SkillCallerScope::root(Some("reader".into()), ToolAccess::CodeModeOnly),
        ));
        let caller = CodeModeCaller::Scoped {
            host_context: labby_codemode::CodeModeHostContext {
                skill_context_token: Some(guard.token().into()),
                ..Default::default()
            },

            capabilities: CodeModeCallerCapabilities {
                can_read: true,
                can_execute: true,
                ..Default::default()
            },
            sub: Some("reader".into()),
        };
        let provider = ProductCodeModeArtifactSearchProvider {
            artifacts: Arc::new(ArtifactStore::new(temp.path().join("artifacts")).unwrap()),
        };
        let config = CodeModeSearchConfig {
            sources: [CodeModeSearchSource::PersonalLabby].into_iter().collect(),
            ..Default::default()
        };
        let result = tokio::time::timeout(
            std::time::Duration::from_secs(3),
            provider.search(
                "using-labby",
                5,
                &[CodeModeCatalogKind::Skill],
                &config,
                &caller,
                CodeModeSurface::Mcp,
                &ToolScope::default(),
            ),
        )
        .await
        .unwrap()
        .unwrap();
        assert!(
            result
                .entries
                .iter()
                .any(|entry| entry.name == "using-labby"),
            "ready authorized first-party matches must survive stalled proxy search"
        );
        assert!(result.incomplete_sources.contains(&"personal_labby".into()));
    }

    #[tokio::test]
    #[cfg(feature = "proxy-testkit")]
    async fn ready_remote_skill_survives_a_stalled_sibling() {
        use crate::skills::aggregate::ToolAccess;
        use crate::skills::facade::{
            SkillCallerScope, SkillRegistryContext, register_code_mode_skill_context,
        };
        use labby_gateway::gateway::manager::{GatewayManager, GatewayRuntimeHandle};
        use labby_gateway::upstream::pool::UpstreamPool;
        use labby_runtime::gateway_config::{GatewayConfig, UpstreamConfig};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let runtime = GatewayRuntimeHandle::default();
        let pool = Arc::new(UpstreamPool::new());
        let body = "---\nname: remote-needle\ndescription: remote needle skill\n---\n";
        let uri = "skill://native/remote-needle/SKILL.md";
        let skill = serde_json::json!({"uri":uri,"frontmatter":{"name":"remote-needle","description":"remote needle skill"},"resources":[{"uri":uri,"digest":labby_runtime::skills::ResourceDigest::of_bytes(body.as_bytes()).to_wire(),"size":body.len()}]});
        pool.insert_scripted_skills_server_for_tests(
            "fast",
            serde_json::json!({"resultType":"complete","skills":[skill.clone()]}),
            skill,
            std::collections::HashMap::from([(uri.to_owned(), body.to_owned())]),
        )
        .await;
        runtime.swap(Some(pool)).await;
        let temp = tempfile::tempdir().unwrap();
        let manager = Arc::new(GatewayManager::new(
            temp.path().join("config.toml"),
            runtime,
        ));
        let mut upstreams = vec![
            serde_json::from_value(
                serde_json::json!({"name":"fast","command":"true","proxy_skills":true}),
            )
            .unwrap(),
        ];
        // More than the eight active slots: queued siblings must not erase
        // the already completed provider's result at the grace deadline.
        for index in 0..9 {
            let upstream: UpstreamConfig = serde_json::from_value(serde_json::json!({
                "name":format!("stalled-{index}"), "url":format!("http://{address}/mcp"), "proxy_skills":true
            })).unwrap();
            upstreams.push(upstream);
        }
        manager
            .seed_config_unchecked_for_tests(GatewayConfig {
                upstream: upstreams,
                ..Default::default()
            })
            .await;
        let guard = register_code_mode_skill_context(SkillRegistryContext::with_manager(
            manager,
            SkillCallerScope::root(Some("reader".into()), ToolAccess::CodeModeOnly),
        ));
        let caller = CodeModeCaller::Scoped {
            host_context: labby_codemode::CodeModeHostContext {
                skill_context_token: Some(guard.token().into()),
                ..Default::default()
            },

            capabilities: CodeModeCallerCapabilities {
                can_read: true,
                can_execute: true,
                ..Default::default()
            },
            sub: Some("reader".into()),
        };
        let provider = ProductCodeModeArtifactSearchProvider {
            artifacts: Arc::new(ArtifactStore::new(temp.path().join("artifacts")).unwrap()),
        };
        let config = CodeModeSearchConfig {
            sources: [CodeModeSearchSource::PersonalLabby].into_iter().collect(),
            ..Default::default()
        };
        let result = tokio::time::timeout(
            std::time::Duration::from_secs(3),
            provider.search(
                "remote-needle",
                5,
                &[CodeModeCatalogKind::Skill],
                &config,
                &caller,
                CodeModeSurface::Mcp,
                &ToolScope::default(),
            ),
        )
        .await
        .unwrap()
        .unwrap();
        assert!(
            result
                .entries
                .iter()
                .any(|entry| entry.name == "remote-needle"),
            "a healthy completed remote Skill must survive an unrelated stalled upstream"
        );
        assert!(result.incomplete_sources.contains(&"personal_labby".into()));
    }

    #[tokio::test]
    async fn non_artifact_kinds_skip_personal_store_access() {
        let temp = tempfile::tempdir().unwrap();
        let artifacts = ArtifactStore::new(temp.path().join("store")).unwrap();
        std::fs::remove_dir(artifacts.root().join("artifacts")).unwrap();
        let provider = ProductCodeModeArtifactSearchProvider {
            artifacts: Arc::new(artifacts),
        };
        let config = CodeModeSearchConfig {
            sources: [CodeModeSearchSource::PersonalLabby].into_iter().collect(),
            ..CodeModeSearchConfig::default()
        };
        let result = provider
            .search(
                "needle",
                5,
                &[
                    CodeModeCatalogKind::Tool,
                    CodeModeCatalogKind::Snippet,
                    CodeModeCatalogKind::Resource,
                ],
                &config,
                &CodeModeCaller::TrustedLocal,
                CodeModeSurface::Cli,
                &ToolScope::default(),
            )
            .await
            .unwrap();
        assert_eq!(result.entries, Vec::<CatalogDescriptor>::new());
        assert!(
            result.incomplete_sources.is_empty(),
            "unrequested local kinds must not read the store"
        );
    }

    #[tokio::test]
    async fn personal_artifact_store_failure_keeps_first_party_skill_hits() {
        let temp = tempfile::tempdir().unwrap();
        let artifacts = ArtifactStore::new(temp.path().join("store")).unwrap();
        std::fs::remove_dir(artifacts.root().join("artifacts")).unwrap();
        let provider = ProductCodeModeArtifactSearchProvider {
            artifacts: Arc::new(artifacts),
        };
        let config = CodeModeSearchConfig {
            sources: [CodeModeSearchSource::PersonalLabby].into_iter().collect(),
            ..CodeModeSearchConfig::default()
        };
        let result = provider
            .search(
                "using-labby",
                5,
                &[CodeModeCatalogKind::Skill],
                &config,
                &CodeModeCaller::TrustedLocal,
                CodeModeSurface::Cli,
                &ToolScope::default(),
            )
            .await
            .unwrap();
        assert!(
            result
                .entries
                .iter()
                .any(|entry| entry.name == "using-labby")
        );
        assert_eq!(result.incomplete_sources, ["personal_labby"]);
    }

    #[test]
    fn fair_merge_does_not_let_first_source_consume_the_budget() {
        let entry = |id: &str| {
            CatalogDescriptor::metadata(CodeModeCatalogKind::Skill, "test", id, id, "", Vec::new())
        };
        let merged = fair_merge(
            vec![
                vec![entry("personal-1"), entry("personal-2")],
                vec![entry("proxied-1"), entry("proxied-2")],
                vec![entry("store-1"), entry("store-2")],
            ],
            3,
        );
        assert_eq!(
            merged
                .iter()
                .map(|entry| entry.id.as_str())
                .collect::<Vec<_>>(),
            ["personal-1", "proxied-1", "store-1"]
        );
    }

    #[test]
    fn scoped_admin_artifact_search_does_not_enumerate_skill_library_records() {
        use labby_runtime::artifacts::{
            ArtifactImportRequest, LibraryActorId, LibraryAuthorization, LibraryGrant,
            LibraryIdempotency, LibraryMutation, LibraryOwnership, LibraryTenantId,
            LibraryTimestamp, SkillLibraryRecord, SkillVisibility, canonical_json,
        };
        let data = tempfile::tempdir().unwrap();
        let store = ArtifactStore::new(data.path().join("store")).unwrap();
        let import = |namespace: &str, name: &str| {
            let source = tempfile::tempdir().unwrap();
            std::fs::write(
                source.path().join("SKILL.md"),
                format!("---\nname: {name}\ndescription: notes\n---\nBody\n"),
            )
            .unwrap();
            store
                .import_local(
                    ArtifactImportRequest::new("skill", namespace, name),
                    source.path(),
                )
                .unwrap()
        };
        // Another tenant's private Skill Library record.
        let library = import("private", "secret-notes");
        let owner = LibraryOwnership::canonical(
            LibraryTenantId::from_canonical_projection("org-b").unwrap(),
            LibraryActorId::from_canonical_projection("bob").unwrap(),
        );
        let now = LibraryTimestamp::parse("2026-11-15T00:00:00Z").unwrap();
        store
            .mutate_library(
                &LibraryAuthorization::from_authorized_access_projection(
                    owner.tenant_id.clone(),
                    owner.owner_id.clone(),
                    LibraryGrant::Owner,
                ),
                &owner,
                0,
                LibraryIdempotency {
                    key: "create-secret".into(),
                    request_digest: canonical_json::digest(&"create-secret").unwrap(),
                    terminal_audit: None,
                },
                LibraryMutation::Create {
                    record: SkillLibraryRecord {
                        artifact_id: library.descriptor.id.clone(),
                        name: "secret-notes".into(),
                        ownership: owner.clone(),
                        visibility: SkillVisibility::Private,
                        archived: false,
                        active_revision_id: None,
                        latest_revision_id: library.current_revision_id.clone(),
                        latest_revision_files: Vec::new(),
                        search_metadata: Vec::new(),
                        provenance_provider: None,
                        materialized: false,
                        created_at: now.clone(),
                        updated_at: now.clone(),
                    },
                },
                now,
            )
            .unwrap();
        // A plain (non-library) draft artifact.
        let draft = import("local", "draft-notes");

        let search = |caller: &CodeModeCaller| {
            ProductCodeModeArtifactSearchProvider::personal_artifacts(
                &store,
                "notes",
                10,
                &[CodeModeCatalogKind::Skill],
                caller,
            )
            .unwrap()
            .into_iter()
            .map(|entry| entry.id)
            .collect::<Vec<_>>()
        };
        let library_id = format!("labby::{}", library.descriptor.id);
        let draft_id = format!("labby::{}", draft.descriptor.id);
        let scoped = |is_admin: bool| CodeModeCaller::Scoped {
            host_context: Default::default(),
            capabilities: CodeModeCallerCapabilities {
                can_read: true,
                can_execute: true,
                is_admin,
                ..Default::default()
            },
            sub: Some("alice".into()),
        };

        let admin = search(&scoped(true));
        assert!(!admin.contains(&library_id), "{admin:?}");
        assert!(
            admin.contains(&draft_id),
            "scoped admins still see local drafts"
        );
        // Vary each publication field independently on the same non-library head.
        let head = store
            .workspace_path(&draft.descriptor.id)
            .unwrap()
            .with_file_name("artifact.json");
        let mut record = draft;
        for (state, visibility, visible) in [
            (PublicationState::Draft, Visibility::Private, false),
            (PublicationState::Draft, Visibility::Public, false),
            (PublicationState::Published, Visibility::Private, false),
            (PublicationState::Published, Visibility::Public, true),
        ] {
            record.publication.state = state;
            record.publication.visibility = visibility;
            std::fs::write(&head, serde_json::to_vec(&record).unwrap()).unwrap();
            let member = search(&scoped(false));
            let expected: Vec<_> = visible.then_some(draft_id.clone()).into_iter().collect();
            assert_eq!(member, expected, "{state:?}, {visibility:?}");
        }
        let operator = search(&CodeModeCaller::TrustedLocal);
        assert!(operator.contains(&library_id) && operator.contains(&draft_id));
    }
}

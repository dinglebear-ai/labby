//! Product-owned, query-driven artifact discovery for Code Mode.

use std::collections::BTreeSet;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::LazyLock;

use futures::{StreamExt, stream};
use labby_codemode::{
    ArtifactSearchResult, CatalogDescriptor, CodeModeCaller, CodeModeCatalogKind, CodeModeSurface,
    ToolScope,
};
use labby_gateway::gateway::code_mode::CodeModeArtifactSearchProvider;
use labby_runtime::artifacts::{ArtifactStore, PublicationState, Visibility};
use labby_runtime::error::ToolError;
use labby_runtime::gateway_config::{CodeModeSearchConfig, CodeModeSearchSource};
use serde_json::Value;
use sha2::{Digest as _, Sha256};

use crate::config::depot::PUBLIC_ID;
use crate::dispatch::depot::manager::Manager;
use crate::skills::facade::{code_mode_caller_skill_context, search_visible_skills_bounded};

// One sentinel beyond the public 50-result limit lets Code Mode report
// truncation when a queried source has more matches than the caller requested.
const MAX_SEARCH_RESULTS: usize = 51;

enum DepotSearchRequest {
    Skills(String),
    Artifacts(String, &'static str, CodeModeCatalogKind),
}

#[derive(Debug)]
struct DepotSearchBucket {
    entries: Vec<CatalogDescriptor>,
    failure: Option<ToolError>,
}

const DEPOT_SEARCH_CONCURRENCY: usize = 4;
const DEPOT_ADMISSION_DEADLINE: std::time::Duration = std::time::Duration::from_secs(1);
const DEPOT_REQUEST_DEADLINE: std::time::Duration = std::time::Duration::from_secs(2);
// Release a slot before the overall deadline so a stalled provider cannot
// prevent later providers in the same source from being queried at all.
const DEPOT_BUCKET_DEADLINE: std::time::Duration = std::time::Duration::from_secs(1);
const PERSONAL_SEARCH_GRACE_AFTER_DEPOT_HIT: std::time::Duration =
    std::time::Duration::from_millis(500);
const PERSONAL_SEARCH_GRACE_AFTER_EMPTY_DEPOT: std::time::Duration =
    std::time::Duration::from_secs(1);
static PERSONAL_ARTIFACT_SCAN_SLOTS: LazyLock<Arc<tokio::sync::Semaphore>> =
    LazyLock::new(|| Arc::new(tokio::sync::Semaphore::new(2)));

type SourceSearch = Result<Option<ArtifactSearchResult>, ToolError>;

async fn join_search_sources<S, A, D>(
    skills: S,
    artifacts: A,
    depot: D,
) -> (SourceSearch, SourceSearch, SourceSearch)
where
    S: Future<Output = SourceSearch>,
    A: Future<Output = SourceSearch>,
    D: Future<Output = SourceSearch>,
{
    tokio::pin!(skills);
    tokio::pin!(artifacts);
    tokio::pin!(depot);
    let mut skill_result = None;
    let mut artifact_result = None;
    let depot_result = loop {
        tokio::select! {
            result = &mut depot => break result,
            result = &mut skills, if skill_result.is_none() => skill_result = Some(result),
            result = &mut artifacts, if artifact_result.is_none() => artifact_result = Some(result),
        }
    };
    if matches!(depot_result, Ok(None)) {
        let (skill_result, artifact_result) = tokio::join!(
            async {
                match skill_result {
                    Some(result) => result,
                    None => skills.await,
                }
            },
            async {
                match artifact_result {
                    Some(result) => result,
                    None => artifacts.await,
                }
            },
        );
        return (skill_result, artifact_result, depot_result);
    }
    let indexed_hit = depot_result
        .as_ref()
        .ok()
        .and_then(Option::as_ref)
        .is_some_and(|result| !result.entries.is_empty());
    let grace = if indexed_hit {
        PERSONAL_SEARCH_GRACE_AFTER_DEPOT_HIT
    } else {
        PERSONAL_SEARCH_GRACE_AFTER_EMPTY_DEPOT
    };
    let (skill_result, artifact_result) = tokio::join!(
        async {
            match skill_result {
                Some(result) => result,
                None => tokio::time::timeout(grace, &mut skills)
                    .await
                    .unwrap_or_else(|_| {
                        Err(search_error(
                            "timeout",
                            "personal Skill search exceeded the grace period after Depot completed",
                        ))
                    }),
            }
        },
        async {
            match artifact_result {
                Some(result) => result,
                None => tokio::time::timeout(grace, &mut artifacts).await.unwrap_or_else(|_| {
                    Err(search_error("timeout", "personal Artifact search exceeded the grace period after Depot completed"))
                }),
            }
        }
    );
    (skill_result, artifact_result, depot_result)
}

// Start buckets in request order (`interleave_sources` alternates sources),
// at most `PROVIDER_CALLS` per provider and `ADMISSION_CALLS` in all: the
// admission skips calls beyond either limit instead of queueing them, so a
// wider fan-out would fail the surplus as `pending`. A bucket whose provider is
// full is passed over, not waited on, so a stalled provider holds only its own
// slots, and a bucket's deadline starts only once it actually calls.
async fn bounded_ordered_until<K, T, F>(
    futures: Vec<(K, F)>,
    max_wait: std::time::Duration,
) -> (Vec<(usize, T)>, Vec<usize>)
where
    K: Ord + Clone,
    F: Future<Output = T>,
{
    use crate::dispatch::depot::scheduler::{ADMISSION_CALLS, PROVIDER_CALLS};

    let count = futures.len();
    let deadline = tokio::time::Instant::now() + max_wait;
    let mut queued = futures
        .into_iter()
        .enumerate()
        .map(|(index, (key, future))| Some((index, key, future)))
        .collect::<Vec<_>>();
    let mut running = std::collections::BTreeMap::<K, usize>::new();
    let mut in_flight = stream::FuturesUnordered::new();
    let mut completed = Vec::new();
    loop {
        while in_flight.len() < ADMISSION_CALLS {
            let Some(next) = queued.iter_mut().find(|entry| {
                entry.as_ref().is_some_and(|(_, key, _)| {
                    running.get(key).copied().unwrap_or(0) < PROVIDER_CALLS
                })
            }) else {
                break;
            };
            let (index, key, future) = next.take().expect("found a queued bucket");
            *running.entry(key.clone()).or_default() += 1;
            in_flight.push(async move {
                let result = tokio::time::timeout(DEPOT_BUCKET_DEADLINE, future)
                    .await
                    .ok();
                (index, key, result)
            });
        }
        let Ok(Some((index, key, result))) =
            tokio::time::timeout_at(deadline, in_flight.next()).await
        else {
            break;
        };
        if let Some(running) = running.get_mut(&key) {
            *running -= 1;
        }
        if let Some(result) = result {
            completed.push((index, result));
        }
    }
    let mut missing = vec![true; count];
    for (index, _) in &completed {
        missing[*index] = false;
    }
    completed.sort_by_key(|(index, _)| *index);
    let pending = missing
        .into_iter()
        .enumerate()
        .filter_map(|(index, missing)| missing.then_some(index))
        .collect();
    (completed, pending)
}

// Admit one request from each source before filling another slot from the
// same source. Otherwise a slow public provider can occupy every concurrency
// slot while a fast team provider waits behind it for the full deadline.
fn interleave_sources<T>(sources: Vec<Vec<T>>) -> Vec<T> {
    let total = sources.iter().map(Vec::len).sum();
    let mut sources = sources.into_iter().map(Vec::into_iter).collect::<Vec<_>>();
    let mut requests = Vec::with_capacity(total);
    loop {
        let mut added = false;
        for source in &mut sources {
            if let Some(request) = source.next() {
                requests.push(request);
                added = true;
            }
        }
        if !added {
            return requests;
        }
    }
}

fn merge_source_buckets(
    request_buckets: Vec<(usize, Vec<CatalogDescriptor>)>,
    source_count: usize,
    limit: usize,
) -> Vec<CatalogDescriptor> {
    let mut by_source = vec![Vec::new(); source_count];
    for (source, bucket) in request_buckets {
        if let Some(source_buckets) = by_source.get_mut(source) {
            source_buckets.push(bucket);
        }
    }
    let sources = by_source
        .into_iter()
        .map(|buckets| fair_merge(buckets, limit))
        .collect();
    fair_merge(sources, limit)
}

pub(crate) struct ProductCodeModeArtifactSearchProvider {
    depot: Arc<Manager>,
    artifacts: Arc<ArtifactStore>,
}

impl ProductCodeModeArtifactSearchProvider {
    pub(crate) fn production(depot: Arc<Manager>) -> Result<Self, ToolError> {
        let artifacts =
            ArtifactStore::new(labby_runtime::lab_home().join("artifacts")).map_err(|error| {
                ToolError::Sdk {
                    sdk_kind: "storage_error".into(),
                    message: format!("open canonical Artifact store: {error}"),
                }
            })?;
        Ok(Self {
            depot,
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

    async fn personal_skills_with_providers(
        &self,
        query: &str,
        limit: usize,
        caller: &CodeModeCaller,
        scope: &ToolScope,
        config: &CodeModeSearchConfig,
        depot_providers: &[(String, String)],
        progress: Option<&std::sync::Mutex<Option<ArtifactSearchResult>>>,
    ) -> Result<ArtifactSearchResult, ToolError> {
        let Some(context) = Self::personal_skill_context(caller, scope) else {
            return Ok(ArtifactSearchResult::default());
        };
        let context = context
            .without_depot_skill_upstreams(depot_providers, &config.depot_skill_upstreams)
            .await;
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

    async fn depot_artifacts_with_providers(
        &self,
        topology: &crate::dispatch::depot::manager::Topology,
        query: &str,
        limit: usize,
        kinds: &[CodeModeCatalogKind],
        sources: &BTreeSet<CodeModeSearchSource>,
        depot_providers: &[(String, String)],
        caller: &CodeModeCaller,
        surface: CodeModeSurface,
    ) -> Result<ArtifactSearchResult, ToolError> {
        let short_query = query.trim().chars().count() < 3;
        if query.trim().is_empty() || (short_query && !kinds.contains(&CodeModeCatalogKind::Skill))
        {
            return Ok(ArtifactSearchResult::default());
        }
        let mut groups = Vec::new();
        if sources.contains(&CodeModeSearchSource::PublicDepot)
            && depot_providers.iter().any(|(id, _)| id == PUBLIC_ID)
        {
            groups.push(vec![PUBLIC_ID.to_owned()]);
        }
        if sources.contains(&CodeModeSearchSource::TeamDepot) {
            let team = depot_providers
                .iter()
                .filter(|(id, _)| id != PUBLIC_ID)
                .map(|(id, _)| id.clone())
                .collect::<Vec<_>>();
            if !team.is_empty() {
                groups.push(team);
            }
        }
        let indexed_skill_search = kinds.contains(&CodeModeCatalogKind::Skill);
        // Generic Depot discovery requires at least three characters. Native
        // Skill search accepts shorter queries, so retain that path instead
        // of silently hiding the corresponding MCP proxy.
        let depot_kinds = if short_query {
            Vec::new()
        } else {
            kinds
                .iter()
                .filter(|kind| **kind != CodeModeCatalogKind::Skill)
                .flat_map(|kind| depot_kinds(*kind))
                .copied()
                .collect::<Vec<_>>()
        };
        if groups.is_empty() || (!indexed_skill_search && depot_kinds.is_empty()) {
            return Ok(ArtifactSearchResult::default());
        }
        let actor = format!(
            "codemode:{}:{}",
            surface.tag(),
            hex::encode(Sha256::digest(
                caller.subject().unwrap_or("trusted-local").as_bytes()
            ))
        );
        // A sparse query may match only one provider and kind. Each request
        // therefore needs the caller's full result budget; dividing it across
        // all possible buckets silently loses matches from the populated one.
        let page_limit = limit.clamp(1, MAX_SEARCH_RESULTS) as u16;
        let mut requests_by_source = Vec::new();
        for (source, providers) in groups.iter().enumerate() {
            let mut requests = Vec::new();
            if indexed_skill_search {
                for provider_id in providers {
                    requests.push((source, DepotSearchRequest::Skills(provider_id.clone())));
                }
            }
            for provider_id in providers {
                for &(wire_kind, catalog_kind) in &depot_kinds {
                    requests.push((
                        source,
                        DepotSearchRequest::Artifacts(provider_id.clone(), wire_kind, catalog_kind),
                    ));
                }
            }
            requests_by_source.push(requests);
        }
        let requests = interleave_sources(requests_by_source);
        let admission = tokio::time::timeout(
            DEPOT_ADMISSION_DEADLINE,
            self.depot
                .scheduler
                .admit(&actor, tokio::time::Instant::now()),
        )
        .await
        .map_err(|_| search_error("capacity", "Depot search admission timed out"))?
        .map_err(|_| search_error("capacity", "Depot search admission is pending"))?;
        let admission = &admission;
        let request_sources = requests
            .iter()
            .map(|(source, _)| *source)
            .collect::<Vec<_>>();
        let request_futures = requests
            .into_iter()
            .map(|(source, request)| {
                let (DepotSearchRequest::Skills(provider_id)
                | DepotSearchRequest::Artifacts(provider_id, _, _)) = &request;
                (provider_id.clone(), async move {
                    let bucket = match request {
                        DepotSearchRequest::Skills(provider_id) => {
                            if let Some(provider) = topology.providers.get(&provider_id) {
                                match provider
                                    .runtime
                                    .search_skills(query, usize::from(page_limit), &admission)
                                    .await
                                {
                                    Ok(value) => Ok(DepotSearchBucket {
                                        entries: project_depot_skill_search(
                                            &provider_id,
                                            value,
                                            usize::from(page_limit),
                                        ),
                                        failure: None,
                                    }),
                                    Err(error) => {
                                        tracing::warn!(
                                            surface = surface.tag(),
                                            provider = %provider_id,
                                            error = %error,
                                            "Code Mode Depot Skill index search degraded"
                                        );
                                        let provider_kind =
                                            crate::dispatch::depot::discovery::failure_kind(error);
                                        let kind = if provider_kind == "pending" {
                                            "capacity"
                                        } else {
                                            provider_kind
                                        };
                                        Err(ToolError::contract(
                                            kind,
                                            "Depot Skill search failed",
                                            serde_json::Map::from_iter([
                                                (
                                                    "providerId".into(),
                                                    serde_json::json!(provider_id),
                                                ),
                                                (
                                                    "providerFailure".into(),
                                                    serde_json::json!(provider_kind),
                                                ),
                                            ]),
                                            None,
                                            None,
                                            None,
                                        ))
                                    }
                                }
                            } else {
                                Err(search_error(
                                    "upstream_error",
                                    "Depot provider disappeared during search",
                                ))
                            }
                        }
                        DepotSearchRequest::Artifacts(provider_id, wire_kind, catalog_kind) => {
                            match crate::dispatch::depot::discovery::discover_selected_admitted(
                                topology,
                                &[provider_id],
                                query,
                                wire_kind,
                                page_limit,
                                &admission,
                            )
                            .await
                            {
                                Ok(response) => {
                                    project_depot_artifact_search(response, catalog_kind)
                                }
                                Err(error) => {
                                    tracing::warn!(
                                        surface = surface.tag(),
                                        artifact_kind = wire_kind,
                                        error = %error,
                                        "Code Mode Depot search provider degraded"
                                    );
                                    Err(search_error(
                                        "upstream_error",
                                        "Depot artifact search failed",
                                    ))
                                }
                            }
                        }
                    };
                    (source, bucket)
                })
            })
            .collect::<Vec<_>>();
        let mut request_buckets = Vec::new();
        let mut failures = Vec::new();
        let mut failed = 0usize;
        let mut incomplete_sources = BTreeSet::new();
        let (completed, pending) =
            bounded_ordered_until(request_futures, DEPOT_REQUEST_DEADLINE).await;
        for (_, (source, bucket)) in completed {
            match bucket {
                Ok(bucket) => {
                    if let Some(error) = bucket.failure {
                        tracing::warn!(surface = surface.tag(), error = %error, "Code Mode Depot search bucket was incomplete");
                        failures.push(error);
                        failed += 1;
                        incomplete_sources.insert(
                            if groups[source].iter().any(|id| id == PUBLIC_ID) {
                                "public_depot".to_owned()
                            } else {
                                "team_depot".to_owned()
                            },
                        );
                    }
                    request_buckets.push((source, bucket.entries));
                }
                Err(error) => {
                    tracing::warn!(surface = surface.tag(), error = %error, "Code Mode Depot search bucket failed");
                    failures.push(error);
                    failed += 1;
                    incomplete_sources.insert(if groups[source].iter().any(|id| id == PUBLIC_ID) {
                        "public_depot".to_owned()
                    } else {
                        "team_depot".to_owned()
                    });
                }
            }
        }
        if !pending.is_empty() {
            tracing::warn!(
                surface = surface.tag(),
                pending = pending.len(),
                deadline_ms = DEPOT_REQUEST_DEADLINE.as_millis(),
                "Code Mode Depot search request deadline reached"
            );
        }
        for index in pending {
            let source = request_sources[index];
            failed += 1;
            failures.push(search_error(
                "timeout",
                "Depot search bucket exceeded the request deadline",
            ));
            incomplete_sources.insert(if groups[source].iter().any(|id| id == PUBLIC_ID) {
                "public_depot".to_owned()
            } else {
                "team_depot".to_owned()
            });
        }
        if request_buckets.is_empty() && failed > 0 {
            return Err(aggregate_search_errors(
                "all Depot search providers failed",
                failures,
            ));
        }
        if failed > 0 {
            tracing::warn!(
                surface = surface.tag(),
                failed,
                succeeded = request_buckets.len(),
                "Code Mode Depot search returned partial results"
            );
        }
        Ok(ArtifactSearchResult {
            entries: merge_source_buckets(request_buckets, groups.len(), limit),
            incomplete_sources: incomplete_sources.into_iter().collect(),
        })
    }

    #[cfg(test)]
    async fn personal_skills(
        &self,
        query: &str,
        limit: usize,
        caller: &CodeModeCaller,
        scope: &ToolScope,
        config: &CodeModeSearchConfig,
    ) -> Result<ArtifactSearchResult, ToolError> {
        let providers =
            authorized_depot_providers(&self.depot.snapshot(), &config.sources, caller).await;
        self.personal_skills_with_providers(query, limit, caller, scope, config, &providers, None)
            .await
    }

    #[cfg(test)]
    async fn depot_artifacts(
        &self,
        query: &str,
        limit: usize,
        kinds: &[CodeModeCatalogKind],
        sources: &BTreeSet<CodeModeSearchSource>,
        caller: &CodeModeCaller,
        surface: CodeModeSurface,
    ) -> Result<ArtifactSearchResult, ToolError> {
        let topology = self.depot.snapshot();
        let providers = authorized_depot_providers(&topology, sources, caller).await;
        self.depot_artifacts_with_providers(
            &topology, query, limit, kinds, sources, &providers, caller, surface,
        )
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
            // Authorize each selected provider once for this request. Both the
            // personal proxy filter and native Depot search use this snapshot.
            let topology = self.depot.snapshot();
            let depot_providers = if kinds.contains(&CodeModeCatalogKind::Skill) {
                Some(bounded_authorized_depot_providers(&topology, &config.sources, caller).await)
            } else {
                None
            };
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
                let providers = depot_providers
                    .as_ref()
                    .and_then(|result| result.as_ref().ok())
                    .map(Vec::as_slice)
                    .unwrap_or_default();
                let result = self
                    .personal_skills_with_providers(
                        query,
                        limit,
                        caller,
                        scope,
                        config,
                        providers,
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
            let search_depot = async {
                if !config.sources.contains(&CodeModeSearchSource::PublicDepot)
                    && !config.sources.contains(&CodeModeSearchSource::TeamDepot)
                {
                    return Ok(None);
                }
                let started = std::time::Instant::now();
                let result = async {
                    let independently_authorized;
                    let providers = if let Some(result) = &depot_providers {
                        result.as_ref().map_err(Clone::clone)?
                    } else {
                        independently_authorized =
                            bounded_authorized_depot_providers(&topology, &config.sources, caller)
                                .await?;
                        &independently_authorized
                    };
                    self.depot_artifacts_with_providers(
                        &topology,
                        query,
                        limit,
                        kinds,
                        &config.sources,
                        providers,
                        caller,
                        surface,
                    )
                    .await
                }
                .await;
                tracing::debug!(
                    surface = surface.tag(),
                    source = "depot",
                    elapsed_ms = started.elapsed().as_millis(),
                    result_count = result.as_ref().map_or(0, |value| value.entries.len()),
                    failed = result.is_err(),
                    "Code Mode artifact source search finished"
                );
                result.map(Some)
            };
            let (personal_skills, personal_artifacts, depot) = join_search_sources(
                search_personal_skills,
                search_personal_artifacts,
                search_depot,
            )
            .await;
            let mut source_buckets = Vec::new();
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
            if !personal_buckets.is_empty() {
                source_buckets.push(fair_merge(personal_buckets, limit));
            }
            match depot {
                Ok(Some(result)) => {
                    source_buckets.push(result.entries);
                    incomplete_sources.extend(result.incomplete_sources);
                }
                Ok(None) => {}
                Err(error) => {
                    tracing::warn!(surface = surface.tag(), source = "depot", error = %error, "Code Mode artifact source search degraded");
                    failures.push(error);
                    if config.sources.contains(&CodeModeSearchSource::PublicDepot) {
                        incomplete_sources.push("public_depot".to_owned());
                    }
                    if config.sources.contains(&CodeModeSearchSource::TeamDepot) {
                        incomplete_sources.push("team_depot".to_owned());
                    }
                }
            }
            if source_buckets.is_empty() && !incomplete_sources.is_empty() {
                return Err(aggregate_search_errors(
                    "all configured artifact search sources failed",
                    failures,
                ));
            }
            incomplete_sources.sort();
            incomplete_sources.dedup();
            Ok(ArtifactSearchResult {
                entries: fair_merge(source_buckets, limit),
                incomplete_sources,
            })
        })
    }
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

fn project_depot_artifact_search(
    response: crate::dispatch::depot::discovery::DiscoveryResponse,
    kind: CodeModeCatalogKind,
) -> Result<DepotSearchBucket, ToolError> {
    let entries = response
        .items
        .into_iter()
        .filter_map(|item| depot_descriptor(item, kind))
        .collect::<Vec<_>>();
    if response.coverage_complete {
        return Ok(DepotSearchBucket {
            entries,
            failure: None,
        });
    }
    // A provider need not implement every optional kind (notably all three
    // Subagent aliases). Unsupported kinds are an empty bucket, not an outage.
    if !response.failures.is_empty()
        && response
            .failures
            .iter()
            .all(|failure| failure.kind == "unsupported_kind")
    {
        return Ok(DepotSearchBucket {
            entries,
            failure: None,
        });
    }
    let pending_kind = if response
        .provider_outcomes
        .iter()
        .any(|provider| provider.state == "pending")
    {
        "capacity"
    } else {
        "upstream_error"
    };
    let failure_kind = response
        .failures
        .first()
        .filter(|first| {
            response
                .failures
                .iter()
                .all(|failure| failure.kind == first.kind)
        })
        .map_or(pending_kind, |failure| failure.kind.as_str());
    let error = ToolError::contract(
        failure_kind,
        "Depot artifact search was incomplete",
        serde_json::Map::from_iter([
            ("failures".into(), serde_json::json!(response.failures)),
            (
                "providerOutcomes".into(),
                serde_json::json!(response.provider_outcomes),
            ),
        ]),
        None,
        None,
        None,
    );
    if entries.is_empty() {
        Err(error)
    } else {
        Ok(DepotSearchBucket {
            entries,
            failure: Some(error),
        })
    }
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

#[cfg(test)]
async fn team_provider_ids(
    topology: &crate::dispatch::depot::manager::Topology,
    caller: &CodeModeCaller,
) -> Vec<String> {
    authorized_depot_providers(
        topology,
        &[CodeModeSearchSource::TeamDepot].into_iter().collect(),
        caller,
    )
    .await
    .into_iter()
    .map(|(id, _)| id)
    .collect()
}

async fn authorized_depot_providers(
    topology: &crate::dispatch::depot::manager::Topology,
    sources: &BTreeSet<CodeModeSearchSource>,
    caller: &CodeModeCaller,
) -> Vec<(String, String)> {
    // A generic custom Depot bearer is not proof of scoped Team authority.
    // Remote callers need a host-managed project binding reauthorized on every
    // search. Bound concurrent checks so one slow project DB read does not
    // serialize every other provider's authorization.
    let checks = topology
        .providers
        .values()
        .enumerate()
        .filter_map(|(index, provider)| {
            let source = if provider.view.id == PUBLIC_ID {
                CodeModeSearchSource::PublicDepot
            } else {
                CodeModeSearchSource::TeamDepot
            };
            sources
                .contains(&source)
                .then(|| (index, provider.view.clone()))
        })
        .collect::<Vec<_>>();
    let caller = Arc::new(caller.clone());
    let checks = checks.into_iter().map(|(index, provider)| {
        let caller = Arc::clone(&caller);
        async move {
            provider_visible_to_caller(&provider, &caller)
                .await
                .then_some((index, provider.id, provider.endpoint))
        }
    });
    let mut selected = stream::iter(checks)
        .buffer_unordered(DEPOT_SEARCH_CONCURRENCY)
        .filter_map(|provider| async move { provider })
        .collect::<Vec<_>>()
        .await;
    selected.sort_by_key(|(index, _, _)| *index);
    selected
        .into_iter()
        .map(|(_, id, endpoint)| (id, endpoint))
        .collect()
}

async fn bounded_authorized_depot_providers(
    topology: &crate::dispatch::depot::manager::Topology,
    sources: &BTreeSet<CodeModeSearchSource>,
    caller: &CodeModeCaller,
) -> Result<Vec<(String, String)>, ToolError> {
    tokio::time::timeout(
        DEPOT_ADMISSION_DEADLINE,
        authorized_depot_providers(topology, sources, caller),
    )
    .await
    .map_err(|_| search_error("timeout", "Depot provider authorization timed out"))
}

async fn provider_visible_to_caller(
    provider: &crate::config::depot::ProviderView,
    caller: &CodeModeCaller,
) -> bool {
    if !provider.enabled {
        return false;
    }
    if !provider.host_managed {
        return provider.id == PUBLIC_ID || matches!(caller, CodeModeCaller::TrustedLocal);
    }
    let Some(project_id) = provider.read_project_id.as_deref() else {
        return false;
    };
    if matches!(caller, CodeModeCaller::TrustedLocal) {
        return true;
    }
    match caller.authority_token() {
        Some(token) => {
            crate::dispatch::code_mode_authority::authorize_artifact_discovery(token, project_id)
                .await
                .is_ok()
        }
        None => false,
    }
}

fn depot_kinds(kind: CodeModeCatalogKind) -> &'static [(&'static str, CodeModeCatalogKind)] {
    match kind {
        CodeModeCatalogKind::Skill => &[("skill", CodeModeCatalogKind::Skill)],
        CodeModeCatalogKind::Command => &[("command", CodeModeCatalogKind::Command)],
        CodeModeCatalogKind::Prompt => &[("prompt", CodeModeCatalogKind::Prompt)],
        CodeModeCatalogKind::Subagent => &[
            ("agent-definition", CodeModeCatalogKind::Subagent),
            ("agent", CodeModeCatalogKind::Subagent),
            ("agent-runtime", CodeModeCatalogKind::Subagent),
        ],
        CodeModeCatalogKind::Tool => &[("tool", CodeModeCatalogKind::Tool)],
        CodeModeCatalogKind::Snippet => &[("snippet", CodeModeCatalogKind::Snippet)],
        CodeModeCatalogKind::Resource => &[],
    }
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

fn depot_descriptor(item: Value, kind: CodeModeCatalogKind) -> Option<CatalogDescriptor> {
    let item = item.as_object()?;
    let provider = item.get("providerId")?.as_str()?;
    let artifact_id = item.get("artifactId")?.as_str()?;
    let descriptor = item
        .get("descriptor")
        .and_then(Value::as_object)
        .unwrap_or(item);
    let name = descriptor
        .get("name")
        .or_else(|| descriptor.get("title"))
        .and_then(Value::as_str)?;
    let namespace = descriptor
        .get("namespace")
        .and_then(Value::as_str)
        .unwrap_or(provider);
    let description = descriptor
        .get("description")
        .and_then(Value::as_str)
        .unwrap_or_default();
    Some(CatalogDescriptor::metadata(
        kind,
        namespace,
        &format!("depot::{provider}::{artifact_id}"),
        name,
        description,
        vec![format!("provider:{provider}")],
    ))
}

fn project_depot_skill_search(
    provider: &str,
    value: Value,
    limit: usize,
) -> Vec<CatalogDescriptor> {
    value
        .get("results")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .take(limit)
        .filter_map(|entry| {
            let entry = entry.as_object()?;
            let uri = entry.get("uri")?.as_str()?;
            let name = entry.get("name")?.as_str()?;
            let namespace = entry
                .get("namespace")
                .and_then(Value::as_str)
                .unwrap_or(provider);
            let description = entry
                .get("description")
                .and_then(Value::as_str)
                .unwrap_or_default();
            Some(CatalogDescriptor::metadata(
                CodeModeCatalogKind::Skill,
                namespace,
                &format!("depot::{provider}::{uri}"),
                name,
                description,
                vec![format!("provider:{provider}"), format!("uri:{uri}")],
            ))
        })
        .collect()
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
    async fn indexed_hit_does_not_wait_for_slow_personal_scan() {
        let started = std::time::Instant::now();
        let personal = async {
            tokio::time::sleep(std::time::Duration::from_secs(3)).await;
            Ok(Some(ArtifactSearchResult::default()))
        };
        let depot = async {
            Ok(Some(ArtifactSearchResult {
                entries: vec![CatalogDescriptor::metadata(
                    CodeModeCatalogKind::Skill,
                    "public",
                    "depot::public::target",
                    "target",
                    "",
                    Vec::new(),
                )],
                incomplete_sources: Vec::new(),
            }))
        };
        let artifacts = async {
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
            Ok(Some(ArtifactSearchResult {
                entries: vec![CatalogDescriptor::metadata(
                    CodeModeCatalogKind::Prompt,
                    "labby",
                    "labby::local",
                    "local",
                    "",
                    Vec::new(),
                )],
                incomplete_sources: Vec::new(),
            }))
        };
        let (personal, artifacts, depot) = join_search_sources(personal, artifacts, depot).await;
        assert!(started.elapsed() < std::time::Duration::from_secs(1));
        assert!(
            personal.is_err(),
            "slow source should be reported incomplete"
        );
        assert_eq!(depot.unwrap().unwrap().entries.len(), 1);
        assert_eq!(artifacts.unwrap().unwrap().entries[0].id, "labby::local");
    }

    #[tokio::test]
    async fn empty_index_search_does_not_wait_for_slow_personal_scan() {
        let started = std::time::Instant::now();
        let personal = async {
            tokio::time::sleep(std::time::Duration::from_secs(3)).await;
            Ok(Some(ArtifactSearchResult::default()))
        };
        let depot = async { Ok(Some(ArtifactSearchResult::default())) };
        let artifacts = async { Ok(Some(ArtifactSearchResult::default())) };
        let (personal, _, depot) = join_search_sources(personal, artifacts, depot).await;
        assert!(started.elapsed() < std::time::Duration::from_secs(2));
        assert!(
            personal.is_err(),
            "slow source should be reported incomplete"
        );
        assert_eq!(
            depot.unwrap().unwrap().entries,
            Vec::<CatalogDescriptor>::new()
        );
    }

    #[tokio::test]
    #[cfg(feature = "proxy-testkit")]
    async fn personal_skill_search_skips_depot_mcp_when_index_is_configured() {
        use crate::skills::aggregate::ToolAccess;
        use crate::skills::facade::{
            SkillCallerScope, SkillRegistryContext, register_code_mode_skill_context,
        };
        use labby_gateway::gateway::manager::{GatewayManager, GatewayRuntimeHandle};
        use labby_runtime::gateway_config::{GatewayConfig, UpstreamConfig};

        let temp = tempfile::tempdir().unwrap();
        let depot_endpoint = crate::config::depot::PUBLIC_ENDPOINT;
        let gateway = Arc::new(GatewayManager::new(
            temp.path().join("config.toml"),
            GatewayRuntimeHandle::default(),
        ));
        let upstream: UpstreamConfig = serde_json::from_value(serde_json::json!({
            "name": "public-depot",
            "url": "http://127.0.0.1:49999/mcp",
            "proxy_skills": true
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
        let preferences = crate::config::depot::DepotPreferences::default();
        let provider = ProductCodeModeArtifactSearchProvider {
            depot: Arc::new(Manager::new(
                &preferences,
                crate::dispatch::depot::manager::SecretSnapshot::default(),
                Default::default(),
            )),
            artifacts: Arc::new(ArtifactStore::new(temp.path().join("artifacts")).unwrap()),
        };
        assert!(
            provider
                .depot
                .snapshot()
                .providers
                .values()
                .any(|entry| entry.view.endpoint == depot_endpoint)
        );

        let mut config = CodeModeSearchConfig::default();
        config
            .depot_skill_upstreams
            .insert("public-depot".into(), PUBLIC_ID.into());
        let result = provider
            .personal_skills("deep-skill", 1, &caller, &ToolScope::default(), &config)
            .await;
        let result = result.unwrap();
        assert!(
            result.entries.is_empty(),
            "Depot MCP discovery must not gate indexed search"
        );
        assert!(
            result.incomplete_sources.is_empty(),
            "Depot MCP must not be scanned through an alternate hostname"
        );

        config.sources = [CodeModeSearchSource::PersonalLabby].into_iter().collect();
        let personal_only = provider
            .personal_skills("deep-skill", 1, &caller, &ToolScope::default(), &config)
            .await
            .unwrap();
        assert_eq!(personal_only.incomplete_sources, ["personal_labby"]);

        config.sources.insert(CodeModeSearchSource::PublicDepot);
        config.depot_skill_upstreams.clear();
        let unbound = provider
            .personal_skills("deep-skill", 1, &caller, &ToolScope::default(), &config)
            .await
            .unwrap();
        assert_eq!(unbound.incomplete_sources, ["personal_labby"]);
    }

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
            depot: Arc::new(Manager::default()),
            artifacts: Arc::new(ArtifactStore::new(temp.path().join("artifacts")).unwrap()),
        };
        let hits = provider
            .personal_skills(
                "using-labby",
                5,
                &caller,
                &ToolScope::default(),
                &CodeModeSearchConfig::default(),
            )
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
            depot: Arc::new(Manager::default()),
            artifacts: Arc::new(ArtifactStore::new(temp.path().join("artifacts")).unwrap()),
        };
        let config = CodeModeSearchConfig {
            sources: [
                CodeModeSearchSource::PersonalLabby,
                CodeModeSearchSource::PublicDepot,
            ]
            .into_iter()
            .collect(),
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
            depot: Arc::new(Manager::new(
                &crate::config::depot::DepotPreferences {
                    public_enabled: false,
                    ..Default::default()
                },
                Default::default(),
                Default::default(),
            )),
            artifacts: Arc::new(ArtifactStore::new(temp.path().join("artifacts")).unwrap()),
        };
        let config = CodeModeSearchConfig {
            sources: [
                CodeModeSearchSource::PersonalLabby,
                CodeModeSearchSource::PublicDepot,
            ]
            .into_iter()
            .collect(),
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

        // Exercise the shorter post-hit grace with the same real remote SEP
        // federation and the production join, using a ready indexed result.
        let progress = std::sync::Mutex::new(None);
        let scope = ToolScope::default();
        let skills = async {
            provider
                .personal_skills_with_providers(
                    "remote-needle",
                    5,
                    &caller,
                    &scope,
                    &config,
                    &[],
                    Some(&progress),
                )
                .await
                .map(Some)
        };
        let depot = async {
            Ok(Some(ArtifactSearchResult {
                entries: vec![CatalogDescriptor::metadata(
                    CodeModeCatalogKind::Skill,
                    "public",
                    "depot::public::target",
                    "target",
                    "",
                    Vec::new(),
                )],
                incomplete_sources: Vec::new(),
            }))
        };
        let (skills, _, depot) = tokio::time::timeout(
            std::time::Duration::from_secs(2),
            join_search_sources(skills, async { Ok(None) }, depot),
        )
        .await
        .unwrap();
        assert!(
            skills.is_err(),
            "unfinished siblings must report incomplete search"
        );
        assert_eq!(depot.unwrap().unwrap().entries.len(), 1);
        assert!(
            progress
                .into_inner()
                .unwrap()
                .unwrap()
                .entries
                .iter()
                .any(|entry| entry.name == "remote-needle")
        );
    }

    #[tokio::test]
    async fn non_artifact_kinds_skip_personal_store_access() {
        let temp = tempfile::tempdir().unwrap();
        let artifacts = ArtifactStore::new(temp.path().join("store")).unwrap();
        std::fs::remove_dir(artifacts.root().join("artifacts")).unwrap();
        let provider = ProductCodeModeArtifactSearchProvider {
            depot: Arc::new(Manager::default()),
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
            depot: Arc::new(Manager::default()),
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

    #[tokio::test]
    async fn depot_search_preserves_team_failure_and_keeps_public_results() {
        use axum::{
            Json, Router,
            http::{HeaderMap, StatusCode},
            routing::{get, post},
        };

        let router = Router::new()
            .route("/api/discovery", get(|| async {
                Json(serde_json::json!({
                    "contractVersion": "depot.discovery/v1",
                    "deploymentId": "catalog", "deploymentEpoch": "boot",
                    "authorityEpoch": "read", "listingEpoch": "1",
                    "snapshotContinuations": true, "maxPageSize": 200
                }))
            }))
            .route("/api/operations/depot.skills.search", post(|headers: HeaderMap| async move {
                if headers.get("authorization").and_then(|value| value.to_str().ok()) == Some("Bearer team-token") {
                    return (StatusCode::SERVICE_UNAVAILABLE, Json(serde_json::json!({"error":"unavailable"})));
                }
                (StatusCode::OK, Json(serde_json::json!({"result": {
                    "results": [{"uri":"skill://depot/public/deep/SKILL.md", "namespace":"public", "name":"deep-public", "description":"indexed"}]
                }})))
            }));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        let preferences = crate::config::depot::DepotPreferences {
            read_project_id: Some("catalog-project".into()),
            public_read_binding: Some(crate::config::depot::PublicReadBinding {
                endpoint: endpoint.clone(),
                bearer_token_env: "LABBY_DEPOT_TEST_PUBLIC_TOKEN".into(),
                deployment_id: "catalog".to_owned().try_into().unwrap(),
            }),
            local_providers: vec![crate::config::depot::LocalProviderConfig {
                id: "team".into(),
                name: "Team".into(),
                endpoint,
                bearer_token_env: "LABBY_DEPOT_TEST_TEAM_TOKEN".into(),
            }],
            ..Default::default()
        };
        let secrets = crate::dispatch::depot::manager::SecretSnapshot::from_values(
            [
                (
                    "LABBY_DEPOT_TEST_PUBLIC_TOKEN".into(),
                    "public-token".into(),
                ),
                ("LABBY_DEPOT_TEST_TEAM_TOKEN".into(), "team-token".into()),
            ]
            .into_iter()
            .collect(),
        );
        let temp = tempfile::tempdir().unwrap();
        let provider = ProductCodeModeArtifactSearchProvider {
            depot: Arc::new(Manager::new(&preferences, secrets, Default::default())),
            artifacts: Arc::new(ArtifactStore::new(temp.path().join("artifacts")).unwrap()),
        };
        let error = provider
            .search(
                "deep",
                5,
                &[CodeModeCatalogKind::Skill],
                &CodeModeSearchConfig {
                    sources: [CodeModeSearchSource::TeamDepot].into_iter().collect(),
                    ..Default::default()
                },
                &CodeModeCaller::TrustedLocal,
                CodeModeSurface::Cli,
                &ToolScope::default(),
            )
            .await
            .unwrap_err();
        assert_eq!(error.kind(), "unavailable");
        let results = provider
            .depot_artifacts(
                "deep",
                5,
                &[CodeModeCatalogKind::Skill],
                &[
                    CodeModeSearchSource::PublicDepot,
                    CodeModeSearchSource::TeamDepot,
                ]
                .into_iter()
                .collect(),
                &CodeModeCaller::TrustedLocal,
                CodeModeSurface::Cli,
            )
            .await
            .unwrap();
        assert_eq!(
            results
                .entries
                .iter()
                .map(|result| result.name.as_str())
                .collect::<Vec<_>>(),
            ["deep-public"]
        );
        assert_eq!(results.incomplete_sources, ["team_depot"]);
        server.abort();
    }

    #[tokio::test]
    async fn depot_search_fan_out_queues_to_provider_call_permits() {
        use axum::{
            Json, Router,
            extract::State,
            routing::{get, post},
        };
        use std::sync::atomic::{AtomicUsize, Ordering};

        const KINDS: [&str; 5] = [
            "command",
            "prompt",
            "agent-definition",
            "agent",
            "agent-runtime",
        ];
        fn identity() -> Value {
            serde_json::json!({
                "contractVersion": "depot.discovery/v1",
                "deploymentId": "catalog", "deploymentEpoch": "boot",
                "authorityEpoch": "read", "listingEpoch": "1",
                "snapshotContinuations": true, "maxPageSize": 200,
                "supportedKinds": ["skill", "command", "prompt", "agent-definition",
                    "agent", "agent-runtime"]
            })
        }
        // (in flight, peak)
        type Load = Arc<(AtomicUsize, AtomicUsize)>;
        async fn slow<T>(load: &Load, reply: T) -> T {
            let now = load.0.fetch_add(1, Ordering::SeqCst) + 1;
            load.1.fetch_max(now, Ordering::SeqCst);
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
            load.0.fetch_sub(1, Ordering::SeqCst);
            reply
        }
        let load: Load = Arc::default();
        let depot = || {
            Router::new()
            .route("/api/discovery", get(|| async { Json(identity()) }))
            .route(
                "/api/discovery/list",
                post(|State(load): State<Load>, Json(request): Json<Value>| async move {
                    let kind = request["kind"].as_str().unwrap().to_owned();
                    let mut reply = identity();
                    reply["result"] = serde_json::json!({
                        "artifacts": [{"id": format!("public-{kind}"), "name": format!("deep {kind}"), "kind": kind}],
                        "total": 1
                    });
                    slow(&load, Json(reply)).await
                }),
            )
            .route(
                "/api/operations/depot.skills.search",
                post(|State(load): State<Load>| async move {
                    slow(&load, Json(serde_json::json!({"result": {"results": [{
                        "uri": "skill://depot/public/deep/SKILL.md",
                        "namespace": "public", "name": "deep-skill", "description": "indexed"
                    }]}})))
                    .await
                }),
            )
            .with_state(Arc::clone(&load))
        };
        // One fake Depot per provider: providers must not share an endpoint.
        let mut endpoints = Vec::new();
        let mut servers = Vec::new();
        for _ in 0..3 {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            endpoints.push(format!("http://{}", listener.local_addr().unwrap()));
            let router = depot();
            servers.push(tokio::spawn(async move {
                axum::serve(listener, router).await.unwrap()
            }));
        }
        let preferences = crate::config::depot::DepotPreferences {
            read_project_id: Some("catalog-project".into()),
            public_read_binding: Some(crate::config::depot::PublicReadBinding {
                endpoint: endpoints[0].clone(),
                bearer_token_env: "LABBY_DEPOT_TEST_PUBLIC_TOKEN".into(),
                deployment_id: "catalog".to_owned().try_into().unwrap(),
            }),
            // Three providers with six buckets each outrun the admission's
            // shared call permits, not only each provider's own.
            local_providers: [("team-a", 1), ("team-b", 2)]
                .map(|(id, server)| crate::config::depot::LocalProviderConfig {
                    id: id.into(),
                    name: id.into(),
                    endpoint: endpoints[server].clone(),
                    bearer_token_env: format!("LABBY_DEPOT_TEST_TEAM_{server}_TOKEN"),
                })
                .into(),
            ..Default::default()
        };
        let secrets = crate::dispatch::depot::manager::SecretSnapshot::from_values(
            [
                (
                    "LABBY_DEPOT_TEST_PUBLIC_TOKEN".into(),
                    "public-token".into(),
                ),
                (
                    "LABBY_DEPOT_TEST_TEAM_1_TOKEN".into(),
                    "team-1-token".into(),
                ),
                (
                    "LABBY_DEPOT_TEST_TEAM_2_TOKEN".into(),
                    "team-2-token".into(),
                ),
            ]
            .into_iter()
            .collect(),
        );
        let temp = tempfile::tempdir().unwrap();
        let provider = ProductCodeModeArtifactSearchProvider {
            depot: Arc::new(Manager::new(&preferences, secrets, Default::default())),
            artifacts: Arc::new(ArtifactStore::new(temp.path().join("artifacts")).unwrap()),
        };
        let results = provider
            .depot_artifacts(
                "deep",
                20,
                &[
                    CodeModeCatalogKind::Skill,
                    CodeModeCatalogKind::Command,
                    CodeModeCatalogKind::Prompt,
                    CodeModeCatalogKind::Subagent,
                ],
                &[
                    CodeModeSearchSource::PublicDepot,
                    CodeModeSearchSource::TeamDepot,
                ]
                .into_iter()
                .collect(),
                &CodeModeCaller::TrustedLocal,
                CodeModeSurface::Cli,
            )
            .await
            .unwrap();

        assert!(
            results.incomplete_sources.is_empty(),
            "every bucket must wait for a call permit, not fail as pending: {:?}",
            results.incomplete_sources
        );
        assert!(results.entries.len() > KINDS.len());
        for server in servers {
            server.abort();
        }
    }

    #[tokio::test]
    async fn depot_skill_search_uses_each_provider_index_with_query_and_limit() {
        use axum::{
            Json, Router,
            extract::State,
            http::HeaderMap,
            routing::{get, post},
        };
        use std::sync::Mutex;

        let calls = Arc::new(Mutex::new(Vec::<(String, Value)>::new()));
        let router = Router::new()
            .route(
                "/api/discovery",
                get(|| async {
                    Json(serde_json::json!({
                        "contractVersion": "depot.discovery/v1",
                        "deploymentId": "catalog",
                        "deploymentEpoch": "boot",
                        "authorityEpoch": "read",
                        "listingEpoch": "1",
                        "snapshotContinuations": true,
                        "maxPageSize": 200
                    }))
                }),
            )
            .route(
                "/api/operations/depot.skills.search",
                post(
                    |State(calls): State<Arc<Mutex<Vec<(String, Value)>>>>,
                     headers: HeaderMap,
                     Json(request): Json<Value>| async move {
                        let bearer = headers
                            .get("authorization")
                            .unwrap()
                            .to_str()
                            .unwrap()
                            .to_owned();
                        calls.lock().unwrap().push((bearer.clone(), request));
                        let provider = if bearer == "Bearer public-token" {
                            "public"
                        } else {
                            "team"
                        };
                        Json(serde_json::json!({"result": {
                            "query": "deep skill",
                            "results": [{
                                "uri": format!("skill://depot/{provider}/skill-70001/SKILL.md"),
                                "namespace": provider,
                                "name": format!("{provider}-deep-skill"),
                                "description": "result past the first catalog page"
                            }]
                        }}))
                    },
                ),
            )
            .with_state(Arc::clone(&calls));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });

        let preferences = crate::config::depot::DepotPreferences {
            read_project_id: Some("catalog-project".into()),
            public_read_binding: Some(crate::config::depot::PublicReadBinding {
                endpoint: endpoint.clone(),
                bearer_token_env: "LABBY_DEPOT_TEST_PUBLIC_TOKEN".into(),
                deployment_id: "catalog".to_owned().try_into().unwrap(),
            }),
            local_providers: vec![crate::config::depot::LocalProviderConfig {
                id: "team".into(),
                name: "Team".into(),
                endpoint,
                bearer_token_env: "LABBY_DEPOT_TEST_TEAM_TOKEN".into(),
            }],
            ..Default::default()
        };
        let secrets = crate::dispatch::depot::manager::SecretSnapshot::from_values(
            [
                (
                    "LABBY_DEPOT_TEST_PUBLIC_TOKEN".into(),
                    "public-token".into(),
                ),
                ("LABBY_DEPOT_TEST_TEAM_TOKEN".into(), "team-token".into()),
            ]
            .into_iter()
            .collect(),
        );
        let temp = tempfile::tempdir().unwrap();
        let provider = ProductCodeModeArtifactSearchProvider {
            depot: Arc::new(Manager::new(&preferences, secrets, Default::default())),
            artifacts: Arc::new(ArtifactStore::new(temp.path().join("artifacts")).unwrap()),
        };
        let results = provider
            .depot_artifacts(
                "deep skill",
                51,
                &[CodeModeCatalogKind::Skill],
                &[
                    CodeModeSearchSource::PublicDepot,
                    CodeModeSearchSource::TeamDepot,
                ]
                .into_iter()
                .collect(),
                &CodeModeCaller::TrustedLocal,
                CodeModeSurface::Cli,
            )
            .await
            .unwrap();

        assert_eq!(results.entries.len(), 2);
        assert!(
            results
                .entries
                .iter()
                .any(|result| result.name == "public-deep-skill")
        );
        assert!(
            results
                .entries
                .iter()
                .any(|result| result.name == "team-deep-skill")
        );
        let short = provider
            .depot_artifacts(
                "de",
                51,
                &[CodeModeCatalogKind::Skill],
                &[
                    CodeModeSearchSource::PublicDepot,
                    CodeModeSearchSource::TeamDepot,
                ]
                .into_iter()
                .collect(),
                &CodeModeCaller::TrustedLocal,
                CodeModeSurface::Cli,
            )
            .await
            .unwrap();
        assert_eq!(short.entries.len(), 2);
        let calls = calls.lock().unwrap();
        assert_eq!(calls.len(), 4, "search must not traverse catalog pages");
        assert!(
            calls
                .iter()
                .any(|(bearer, _)| bearer == "Bearer public-token")
        );
        assert!(
            calls
                .iter()
                .any(|(bearer, _)| bearer == "Bearer team-token")
        );
        assert_eq!(
            calls
                .iter()
                .filter(|(_, request)| request
                    == &serde_json::json!({"query": "deep skill", "limit": 51}))
                .count(),
            2
        );
        assert_eq!(
            calls
                .iter()
                .filter(|(_, request)| request == &serde_json::json!({"query": "de", "limit": 51}))
                .count(),
            2
        );
        server.abort();
    }

    #[test]
    fn user_kinds_map_to_exact_depot_indexes() {
        assert_eq!(
            depot_kinds(CodeModeCatalogKind::Tool),
            &[("tool", CodeModeCatalogKind::Tool)]
        );
        assert_eq!(
            depot_kinds(CodeModeCatalogKind::Snippet),
            &[("snippet", CodeModeCatalogKind::Snippet)]
        );
        assert_eq!(
            depot_kinds(CodeModeCatalogKind::Skill),
            &[("skill", CodeModeCatalogKind::Skill)]
        );
        assert_eq!(
            depot_kinds(CodeModeCatalogKind::Command),
            &[("command", CodeModeCatalogKind::Command)]
        );
        assert_eq!(
            depot_kinds(CodeModeCatalogKind::Prompt),
            &[("prompt", CodeModeCatalogKind::Prompt)]
        );
        assert_eq!(depot_kinds(CodeModeCatalogKind::Subagent).len(), 3);
    }

    #[test]
    fn projected_depot_identity_includes_provider() {
        let descriptor = depot_descriptor(
            serde_json::json!({
                "providerId": "public",
                "artifactId": "skill-70001",
                "descriptor": {
                    "name": "deep-skill",
                    "namespace": "community",
                    "description": "indexed result"
                }
            }),
            CodeModeCatalogKind::Skill,
        )
        .unwrap();
        assert_eq!(descriptor.id, "depot::public::skill-70001");
        assert_eq!(descriptor.namespace, "community");
    }

    #[test]
    fn native_depot_skill_search_projects_deep_index_result_without_listing() {
        let results = project_depot_skill_search(
            "public",
            serde_json::json!({
                "query": "deep skill",
                "results": [{
                    "uri": "skill://depot/community/skill-70001/SKILL.md",
                    "namespace": "community",
                    "name": "skill-70001",
                    "description": "returned directly by Depot's search index"
                }]
            }),
            5,
        );
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].name, "skill-70001");
        assert!(
            results[0]
                .tags
                .contains(&"uri:skill://depot/community/skill-70001/SKILL.md".into())
        );
    }

    #[test]
    fn pending_depot_discovery_is_capacity_incomplete() {
        let response = serde_json::from_value(serde_json::json!({
            "schemaVersion": "1", "scope": "public", "scopeEpoch": "epoch",
            "items": [], "providerOutcomes": [{"providerId": "public", "state": "pending"}],
            "failures": [], "coverageComplete": false, "knownTotal": null,
            "totalIsExact": false, "state": "deferred", "nextCursor": null
        }))
        .unwrap();
        let error =
            project_depot_artifact_search(response, CodeModeCatalogKind::Prompt).unwrap_err();
        assert_eq!(error.kind(), "capacity");
    }

    #[test]
    fn partial_depot_artifact_search_keeps_successful_provider_matches() {
        let response = serde_json::from_value(serde_json::json!({
            "schemaVersion": "1", "scope": "team", "scopeEpoch": "epoch",
            "items": [{"providerId": "team-a", "artifactId": "found", "name": "found-prompt"}],
            "providerOutcomes": [
                {"providerId": "team-a", "state": "exhausted"},
                {"providerId": "team-b", "state": "failed"}
            ],
            "failures": [{"providerId": "team-b", "kind": "unauthorized"}],
            "coverageComplete": false, "knownTotal": 1, "totalIsExact": false,
            "state": "partial", "nextCursor": null
        }))
        .unwrap();
        let projected =
            project_depot_artifact_search(response, CodeModeCatalogKind::Prompt).unwrap();
        assert_eq!(projected.entries.len(), 1);
        assert_eq!(projected.entries[0].name, "found-prompt");
        assert_eq!(projected.failure.unwrap().kind(), "unauthorized");
    }

    #[test]
    fn depot_artifact_failure_preserves_provider_classification() {
        for kind in [
            "unauthorized",
            "configuration",
            "incompatible",
            "unavailable",
            "catalog_changed",
        ] {
            let response = serde_json::from_value(serde_json::json!({
                "schemaVersion": "1", "scope": "public", "scopeEpoch": "epoch",
                "items": [], "providerOutcomes": [{"providerId": "public", "state": "failed"}],
                "failures": [{"providerId": "public", "kind": kind}],
                "coverageComplete": false, "knownTotal": null, "totalIsExact": false,
                "state": "partial", "nextCursor": null
            }))
            .unwrap();
            let error =
                project_depot_artifact_search(response, CodeModeCatalogKind::Prompt).unwrap_err();
            assert_eq!(error.kind(), kind);
            assert_eq!(
                error.extra_fields()["failures"],
                serde_json::json!([
                    {"providerId": "public", "kind": kind}
                ])
            );
        }
    }

    #[test]
    fn unsupported_optional_depot_kind_is_empty_but_other_incompleteness_fails() {
        let response = |failure_kind: &str| {
            serde_json::from_value(serde_json::json!({
                "schemaVersion": "1", "scope": "public", "scopeEpoch": "epoch",
                "items": [], "providerOutcomes": [{"providerId": "public", "state": "failed"}],
                "failures": [{"providerId": "public", "kind": failure_kind}],
                "coverageComplete": false, "knownTotal": null, "totalIsExact": false,
                "state": "partial", "nextCursor": null
            }))
            .unwrap()
        };
        assert_eq!(
            project_depot_artifact_search(
                response("unsupported_kind"),
                CodeModeCatalogKind::Subagent
            )
            .unwrap()
            .entries,
            Vec::<CatalogDescriptor>::new()
        );
        assert!(
            project_depot_artifact_search(
                response("upstream_error"),
                CodeModeCatalogKind::Subagent
            )
            .is_err()
        );
    }

    #[test]
    fn fair_merge_does_not_let_first_source_consume_the_budget() {
        let entry = |id: &str| {
            CatalogDescriptor::metadata(CodeModeCatalogKind::Skill, "test", id, id, "", Vec::new())
        };
        let merged = fair_merge(
            vec![
                vec![entry("personal-1"), entry("personal-2")],
                vec![entry("public-1"), entry("public-2")],
                vec![entry("team-1"), entry("team-2")],
            ],
            3,
        );
        assert_eq!(
            merged
                .iter()
                .map(|entry| entry.id.as_str())
                .collect::<Vec<_>>(),
            ["personal-1", "public-1", "team-1"]
        );
    }

    #[tokio::test]
    async fn delayed_public_requests_do_not_starve_queued_team_requests() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::time::Duration;

        let active = Arc::new(AtomicUsize::new(0));
        let peak = Arc::new(AtomicUsize::new(0));
        let requests = (0..12).map(|index| {
            let active = Arc::clone(&active);
            let peak = Arc::clone(&peak);
            (index / 6, async move {
                let now = active.fetch_add(1, Ordering::SeqCst) + 1;
                peak.fetch_max(now, Ordering::SeqCst);
                // The first six model Public's default Skill, Command, Prompt,
                // and Subagent index requests; the queued six model Team.
                if index < 6 {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
                active.fetch_sub(1, Ordering::SeqCst);
                let (source, namespace) = if index < 6 {
                    (0, "public")
                } else {
                    (1, "team")
                };
                (
                    source,
                    vec![CatalogDescriptor::metadata(
                        CodeModeCatalogKind::Skill,
                        namespace,
                        &format!("{namespace}-{index}"),
                        &format!("{namespace}-{index}"),
                        "",
                        Vec::new(),
                    )],
                )
            })
        });

        let (completed, pending) =
            bounded_ordered_until(requests.collect(), Duration::from_secs(1)).await;
        assert_eq!(pending, Vec::<usize>::new());
        let buckets = completed
            .into_iter()
            .map(|(_, bucket)| bucket)
            .collect::<Vec<_>>();

        assert!(peak.load(Ordering::SeqCst) <= DEPOT_SEARCH_CONCURRENCY);
        assert!(buckets[..6].iter().all(|(source, _)| *source == 0));
        assert!(buckets[6..].iter().all(|(source, _)| *source == 1));
        for limit in 2..=5 {
            let merged = merge_source_buckets(buckets.clone(), 2, limit);
            assert_eq!(merged.len(), limit);
            assert!(merged.iter().any(|entry| entry.namespace == "public"));
            assert!(merged.iter().any(|entry| entry.namespace == "team"));
        }
    }

    #[tokio::test]
    async fn bounded_depot_requests_keep_fast_bucket_when_another_stalls() {
        let started = std::time::Instant::now();
        let requests = (0..2).map(|index| {
            (index, async move {
                if index == 1 {
                    tokio::time::sleep(std::time::Duration::from_secs(3)).await;
                }
                index
            })
        });
        let (completed, missing) =
            bounded_ordered_until(requests.collect(), std::time::Duration::from_millis(100)).await;
        assert!(started.elapsed() < std::time::Duration::from_secs(1));
        assert_eq!(completed, [(0, 0)]);
        assert_eq!(missing, [1]);
    }

    #[tokio::test]
    async fn stalled_public_buckets_do_not_starve_fast_team_skill() {
        use std::time::Duration;

        let make_requests = |source| {
            (0..6)
                .map(|_| {
                    (source, async move {
                        if source == 0 {
                            tokio::time::sleep(Duration::from_secs(3)).await;
                        }
                        source
                    })
                })
                .collect()
        };
        let requests = interleave_sources(vec![make_requests(0), make_requests(1)]);
        let (completed, pending) =
            bounded_ordered_until(requests, Duration::from_millis(100)).await;
        assert!(
            completed
                .iter()
                .any(|(index, source)| *index == 1 && *source == 1)
        );
        assert!(pending.contains(&0));
    }

    #[tokio::test]
    async fn stalled_team_providers_do_not_starve_public_buckets() {
        use std::time::Duration;

        // Four stalled Team providers sort before `public` and have two
        // buckets each; public's six fast buckets must still all run.
        let bucket = |id: &str| {
            let public = id == "public";
            (id.to_owned(), async move {
                if !public {
                    tokio::time::sleep(Duration::from_secs(3)).await;
                }
                public
            })
        };
        let public = (0..6).map(|_| bucket("public")).collect();
        let team = ["a", "b", "c", "d"]
            .into_iter()
            .flat_map(|id| [bucket(id), bucket(id)])
            .collect();
        let requests = interleave_sources(vec![public, team]);
        let (completed, _) = bounded_ordered_until(requests, Duration::from_secs(2)).await;
        assert_eq!(completed.iter().filter(|(_, public)| *public).count(), 6);
    }

    #[tokio::test]
    async fn stalled_team_providers_do_not_starve_later_fast_provider() {
        use std::time::Duration;

        // Each request models a different Team provider.
        let requests = (0..5).map(|index| {
            (index, async move {
                if index < DEPOT_SEARCH_CONCURRENCY {
                    tokio::time::sleep(Duration::from_secs(3)).await;
                }
                index
            })
        });
        let (completed, pending) =
            bounded_ordered_until(requests.collect(), Duration::from_secs(2)).await;
        assert_eq!(completed, [(4, 4)]);
        assert_eq!(pending, [0, 1, 2, 3]);
    }

    #[tokio::test]
    async fn scoped_caller_without_request_authority_gets_no_team_rows() {
        let mut preferences = crate::config::depot::DepotPreferences {
            public_enabled: false,
            read_project_id: Some("project-a".into()),
            ..Default::default()
        };
        preferences
            .local_providers
            .push(crate::config::depot::LocalProviderConfig {
                id: "team".into(),
                name: "Team".into(),
                endpoint: "http://127.0.0.1:9".into(),
                bearer_token_env: "LABBY_DEPOT_TEST_TEAM_TOKEN".into(),
            });
        let secrets = crate::dispatch::depot::manager::SecretSnapshot::from_values(
            [("LABBY_DEPOT_TEST_TEAM_TOKEN".into(), "secret".into())]
                .into_iter()
                .collect(),
        );
        let provider = ProductCodeModeArtifactSearchProvider {
            depot: Arc::new(Manager::new(&preferences, secrets, Default::default())),
            artifacts: Arc::new(
                ArtifactStore::new(tempfile::tempdir().unwrap().path().join("artifacts")).unwrap(),
            ),
        };
        let caller = CodeModeCaller::Scoped {
            host_context: Default::default(),
            capabilities: CodeModeCallerCapabilities {
                can_read: true,
                ..Default::default()
            },
            sub: Some("reader".into()),
        };
        let results = provider
            .depot_artifacts(
                "indexed skill",
                10,
                &[CodeModeCatalogKind::Skill],
                &[CodeModeSearchSource::TeamDepot].into_iter().collect(),
                &caller,
                CodeModeSurface::Mcp,
            )
            .await;
        assert_eq!(results.unwrap().entries, Vec::<CatalogDescriptor>::new());
    }

    #[tokio::test]
    async fn scoped_caller_without_request_authority_cannot_use_bound_public_provider() {
        let caller = CodeModeCaller::Scoped {
            host_context: Default::default(),
            capabilities: CodeModeCallerCapabilities {
                can_read: true,
                ..Default::default()
            },
            sub: Some("reader".into()),
        };
        let bound = crate::config::depot::ProviderView {
            id: PUBLIC_ID.into(),
            name: "Bound Public".into(),
            endpoint: "http://127.0.0.1:9".into(),
            enabled: true,
            auth_mode: crate::config::depot::AuthMode::Bearer,
            bearer_token_env: Some("LABBY_TEST_PUBLIC_TOKEN".into()),
            host_managed: true,
            read_project_id: Some("project-a".into()),
            expected_deployment_id: None,
        };
        assert!(!provider_visible_to_caller(&bound, &caller).await);

        let anonymous = crate::config::depot::ProviderView {
            host_managed: false,
            read_project_id: None,
            auth_mode: crate::config::depot::AuthMode::Anonymous,
            bearer_token_env: None,
            ..bound
        };
        assert!(provider_visible_to_caller(&anonymous, &caller).await);
        assert!(
            !provider_visible_to_caller(
                &crate::config::depot::ProviderView {
                    enabled: false,
                    ..anonymous
                },
                &caller,
            )
            .await
        );
    }

    #[tokio::test]
    async fn configured_team_provider_is_local_only_without_project_binding() {
        let team = crate::config::depot::ProviderView {
            id: "team".into(),
            name: "Configured Team".into(),
            endpoint: "https://team.example.test".into(),
            enabled: true,
            auth_mode: crate::config::depot::AuthMode::Bearer,
            bearer_token_env: Some("LABBY_DEPOT_TEST_TEAM_TOKEN".into()),
            host_managed: false,
            read_project_id: None,
            expected_deployment_id: None,
        };
        assert!(provider_visible_to_caller(&team, &CodeModeCaller::TrustedLocal).await);

        let scoped = CodeModeCaller::Scoped {
            host_context: Default::default(),
            capabilities: CodeModeCallerCapabilities {
                can_read: true,
                ..Default::default()
            },
            sub: Some("reader".into()),
        };
        assert!(!provider_visible_to_caller(&team, &scoped).await);

        let preferences = crate::config::depot::DepotPreferences {
            providers: vec![
                toml::Value::try_from(crate::config::depot::ProviderConfig {
                    id: "team".into(),
                    name: "Configured Team".into(),
                    endpoint: "https://team.example.test".into(),
                    enabled: true,
                    auth_mode: crate::config::depot::AuthMode::Bearer,
                    bearer_token_env: Some("LABBY_DEPOT_TEST_TEAM_TOKEN".into()),
                })
                .unwrap(),
            ],
            ..Default::default()
        };
        let manager = Manager::new(
            &preferences,
            crate::dispatch::depot::manager::SecretSnapshot::from_values(
                [("LABBY_DEPOT_TEST_TEAM_TOKEN".into(), "secret".into())]
                    .into_iter()
                    .collect(),
            ),
            Default::default(),
        );
        let topology = manager.snapshot();
        assert_eq!(
            team_provider_ids(&topology, &CodeModeCaller::TrustedLocal).await,
            ["team"]
        );
        assert_eq!(
            team_provider_ids(&topology, &scoped).await,
            Vec::<String>::new()
        );
    }

    #[tokio::test]
    async fn bound_depot_provider_requires_live_project_discovery_authority() {
        use crate::access::{AccessRuntime, AuthorityCeiling, test_support};
        use crate::dispatch::code_mode_authority::register_personal_authority;
        let (dir, _store, owner) = test_support::fixture().await;
        let access = Arc::new(AccessRuntime::initialize(dir.path().join("access.db")).await);
        let provider = crate::config::depot::ProviderView {
            id: "team".into(),
            name: "Team".into(),
            endpoint: "https://team.example.test".into(),
            enabled: true,
            auth_mode: crate::config::depot::AuthMode::Bearer,
            bearer_token_env: None,
            host_managed: true,
            read_project_id: Some("bootstrap-default".into()),
            expected_deployment_id: None,
        };
        for (subject, identity, visible) in [
            ("owner-subject", owner, true),
            ("outsider", test_support::browser("outsider"), false),
        ] {
            let auth = labby_auth::auth_context::AuthContext {
                sub: subject.into(),
                actor_key: None,
                scopes: vec!["lab:read".into()],
                issuer: "test".into(),
                via_session: true,
                csrf_token: None,
                email: None,
            };
            let guard = register_personal_authority(
                access.clone(),
                identity,
                AuthorityCeiling::from_auth_context(&auth),
                auth.sub,
                None,
            );
            let caller = CodeModeCaller::WithAuthority {
                caller: Box::new(CodeModeCaller::Scoped {
                    host_context: Default::default(),
                    capabilities: CodeModeCallerCapabilities {
                        can_read: true,
                        ..Default::default()
                    },
                    sub: Some(subject.into()),
                }),
                authority_token: guard.token().to_owned(),
            };
            assert_eq!(
                provider_visible_to_caller(&provider, &caller).await,
                visible
            );
            drop(guard);
            assert!(!provider_visible_to_caller(&provider, &caller).await);
        }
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

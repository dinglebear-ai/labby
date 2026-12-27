//! Surface-neutral canonical Skills registry orchestration.
//!
//! This module combines first-party/operator skills with route-scoped upstream
//! skills without depending on MCP request types. Native SEP handlers, the
//! compatibility service, CLI, and API all consume this facade.

#[cfg(feature = "gateway")]
use std::collections::BTreeMap;
use std::collections::BTreeSet;
use std::sync::{Arc, LazyLock};

use base64::Engine as _;
use labby_runtime::artifacts::{LibraryActorId, LibraryTenantId, SkillVisibility};
use labby_runtime::error::ToolError;
use labby_runtime::skills::parse_skill_uri;
use labby_runtime::skills::wire::{
    CACHE_SCOPE_PRIVATE, CACHE_SCOPE_PUBLIC, SkillEntry, SkillsListResult,
};
#[cfg(feature = "gateway")]
use labby_runtime::skills::{
    SkillDiscoverRequest, SkillGetRequest, SkillId, SkillProvider, SkillProviderDeadline,
    SkillResourceReadRequest,
};
use labby_runtime::skills::{SkillProviderEntry, SkillProviderError, limits};

#[cfg(feature = "gateway")]
use futures::{StreamExt, stream};
#[cfg(feature = "gateway")]
use labby_gateway::gateway::manager::GatewayManager;
#[cfg(feature = "gateway")]
use labby_gateway::upstream::pool::{SepSkillProvider, UpstreamPool};

use super::aggregate::{self, ToolAccess};
use super::registry::{FirstPartyGeneration, first_party_generation_manager};

const NATIVE_SKILLS_LIST_PAGE_SIZE: usize = 128;
const FIRST_PARTY_SKILLS_LIST_TTL_MS: u64 = 30_000;

static CODE_MODE_SKILL_CONTEXTS: LazyLock<dashmap::DashMap<String, Arc<SkillRegistryContext>>> =
    LazyLock::new(dashmap::DashMap::new);

/// Keeps one request-bound canonical Skills context alive for a Code Mode run.
pub(crate) struct CodeModeSkillContextGuard {
    token: String,
}

impl CodeModeSkillContextGuard {
    #[must_use]
    pub(crate) fn token(&self) -> &str {
        &self.token
    }
}

impl Drop for CodeModeSkillContextGuard {
    fn drop(&mut self) {
        CODE_MODE_SKILL_CONTEXTS.remove(&self.token);
    }
}

#[must_use]
pub(crate) fn register_code_mode_skill_context(
    context: SkillRegistryContext,
) -> CodeModeSkillContextGuard {
    let token = format!("skillctx_{}", ulid::Ulid::new());
    CODE_MODE_SKILL_CONTEXTS.insert(token.clone(), Arc::new(context));
    CodeModeSkillContextGuard { token }
}

#[must_use]
pub(crate) fn code_mode_skill_context(token: &str) -> Option<Arc<SkillRegistryContext>> {
    CODE_MODE_SKILL_CONTEXTS
        .get(token)
        .map(|entry| entry.value().clone())
}

/// Resolve the caller's Skills authorization for Code Mode host operations.
#[cfg(feature = "gateway")]
pub(crate) fn code_mode_caller_skill_context(
    caller: &labby_codemode::CodeModeCaller,
    scope: &labby_codemode::ToolScope,
) -> Option<Arc<SkillRegistryContext>> {
    use labby_codemode::CodeModeCaller;
    match caller.without_authority() {
        CodeModeCaller::TrustedLocal => match scope.request_skill_context() {
            Some(token) => token.and_then(code_mode_skill_context),
            None => Some(Arc::new(SkillRegistryContext::first_party_only())),
        },
        CodeModeCaller::Scoped { host_context, .. } => host_context
            .skill_context_token
            .as_deref()
            .and_then(code_mode_skill_context),
        _ => None,
    }
}

/// Caller-dependent inputs that affect which skills may be observed.
///
/// None for allowed_upstreams means every configured upstream is route-visible.
/// Some(empty) means first-party only and is the safe default.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SkillCallerScope {
    allowed_upstreams: Option<BTreeSet<String>>,
    subject: Option<String>,
    tool_access: ToolAccess,
}

impl Default for SkillCallerScope {
    fn default() -> Self {
        Self::first_party_only()
    }
}

impl SkillCallerScope {
    #[must_use]
    pub(crate) fn first_party_only() -> Self {
        Self {
            allowed_upstreams: Some(BTreeSet::new()),
            subject: None,
            tool_access: ToolAccess::Direct,
        }
    }

    #[must_use]
    pub(crate) fn root(subject: Option<String>, tool_access: ToolAccess) -> Self {
        Self {
            allowed_upstreams: None,
            subject,
            tool_access,
        }
    }

    #[must_use]
    pub(crate) fn restricted(
        allowed_upstreams: impl IntoIterator<Item = String>,
        subject: Option<String>,
        tool_access: ToolAccess,
    ) -> Self {
        Self {
            allowed_upstreams: Some(allowed_upstreams.into_iter().collect()),
            subject,
            tool_access,
        }
    }

    #[must_use]
    pub(crate) fn allows_upstream(&self, name: &str) -> bool {
        self.allowed_upstreams
            .as_ref()
            .is_none_or(|allowed| allowed.contains(name))
    }

    #[must_use]
    pub(crate) fn subject(&self) -> Option<&str> {
        self.subject.as_deref()
    }

    #[must_use]
    pub(crate) const fn tool_access(&self) -> ToolAccess {
        self.tool_access
    }
}

/// Runtime dependencies for canonical Skills operations.
///
/// A missing manager is intentionally first-party-only. The facade never falls
/// back to process-global gateway state because doing so would erase protected
/// route and OAuth-subject boundaries.
#[derive(Clone)]
pub(crate) struct SkillRegistryContext {
    first_party: Arc<FirstPartyGeneration>,
    #[cfg(feature = "gateway")]
    manager: Option<Arc<GatewayManager>>,
    scope: SkillCallerScope,
    artifact_access: Option<ArtifactAccessSnapshot>,
}

#[derive(Debug, Clone)]
pub(crate) struct ArtifactAccessSnapshot {
    tenant_id: LibraryTenantId,
    actor_id: LibraryActorId,
    project_id: LibraryActorId,
    team_ids: BTreeSet<LibraryActorId>,
    is_admin: bool,
    is_platform_admin: bool,
}

impl ArtifactAccessSnapshot {
    pub(crate) fn new(
        tenant_id: LibraryTenantId,
        actor_id: LibraryActorId,
        project_id: LibraryActorId,
        team_ids: BTreeSet<LibraryActorId>,
        is_admin: bool,
        is_platform_admin: bool,
    ) -> Self {
        Self {
            tenant_id,
            actor_id,
            project_id,
            team_ids,
            is_admin,
            is_platform_admin,
        }
    }

    pub(crate) fn permits(
        &self,
        ownership: &labby_runtime::artifacts::LibraryOwnership,
        visibility: SkillVisibility,
    ) -> bool {
        labby_runtime::artifacts::permits_skill_library_record(
            &self.tenant_id,
            &self.actor_id,
            &self.project_id,
            &self.team_ids,
            self.is_admin,
            self.is_platform_admin,
            ownership,
            visibility,
            true,
        )
    }
}

impl SkillRegistryContext {
    /// Bind retained catalog pages to the current canonical authorization view.
    /// Generation is intentionally excluded: retained pages own their generation.
    pub(crate) fn catalog_visibility_key(&self) -> String {
        use sha2::Digest as _;
        let access = self.artifact_access.as_ref().map(|access| {
            serde_json::json!({
                "tenant": access.tenant_id,
                "actor": access.actor_id,
                "project": access.project_id,
                "teams": access.team_ids,
                "admin": access.is_admin,
                "platformAdmin": access.is_platform_admin,
            })
        });
        let mut visible_uris = self
            .first_party
            .providers
            .discover()
            .iter()
            .filter(|entry| self.permits_first_party_entry(entry))
            .map(|entry| entry.validated().entry.uri.clone())
            .collect::<Vec<_>>();
        visible_uris.sort_unstable();
        visible_uris.dedup();
        let view = serde_json::json!({
            "visibleFirstPartyUris": visible_uris,
            "allowedUpstreams": self.scope.allowed_upstreams,
            "subject": self.scope.subject,
            "toolAccess": format!("{:?}", self.scope.tool_access),
            "artifactAccess": access,
        });
        hex::encode(sha2::Sha256::digest(view.to_string().as_bytes()))
    }

    #[must_use]
    pub(crate) fn first_party_only() -> Self {
        Self {
            first_party: first_party_generation_manager().generation(),
            #[cfg(feature = "gateway")]
            manager: None,
            scope: SkillCallerScope::first_party_only(),
            artifact_access: None,
        }
    }

    #[cfg(feature = "gateway")]
    #[must_use]
    pub(crate) fn with_manager(manager: Arc<GatewayManager>, scope: SkillCallerScope) -> Self {
        Self {
            first_party: first_party_generation_manager().generation(),
            manager: Some(manager),
            scope,
            artifact_access: None,
        }
    }

    #[cfg(test)]
    #[must_use]
    pub(crate) fn from_generation(first_party: Arc<FirstPartyGeneration>) -> Self {
        Self {
            first_party,
            #[cfg(feature = "gateway")]
            manager: None,
            scope: SkillCallerScope::first_party_only(),
            artifact_access: None,
        }
    }

    #[cfg(all(test, feature = "gateway", feature = "proxy-testkit"))]
    #[must_use]
    pub(crate) fn from_generation_with_manager(
        first_party: Arc<FirstPartyGeneration>,
        manager: Arc<GatewayManager>,
        scope: SkillCallerScope,
    ) -> Self {
        Self {
            first_party,
            manager: Some(manager),
            scope,
            artifact_access: None,
        }
    }

    /// Restrict execution discovery before any federation. The intersection
    /// can only narrow request authority; generation, subject and Artifact
    /// access remain the same immutable request snapshot.
    #[cfg(any(all(feature = "gateway", feature = "skills"), test))]
    pub(crate) fn narrowed_to_upstreams(&self, allowed: Option<&BTreeSet<String>>) -> Self {
        let mut narrowed = self.clone();
        if let Some(allowed) = allowed {
            narrowed.scope.allowed_upstreams = Some(
                allowed
                    .iter()
                    .filter(|name| self.scope.allows_upstream(name))
                    .cloned()
                    .collect(),
            );
        }
        narrowed
    }

    #[must_use]
    pub(crate) fn generation_id(&self) -> u64 {
        self.first_party.id
    }

    #[must_use]
    pub(crate) fn generation_digest(&self) -> &str {
        &self.first_party.digest
    }

    pub(crate) fn with_artifact_access(mut self, access: ArtifactAccessSnapshot) -> Self {
        self.artifact_access = Some(access);
        self
    }

    fn permits_first_party_uri(&self, uri: &str) -> bool {
        let Some(metadata) = self.first_party.providers.artifact_access(uri) else {
            return true;
        };
        self.artifact_access.as_ref().is_some_and(|access| {
            metadata
                .iter()
                .all(|owner| access.permits(&owner.ownership, owner.visibility))
        })
    }

    fn permits_first_party_entry(&self, entry: &SkillProviderEntry) -> bool {
        self.permits_first_party_uri(entry.descriptor().id.source_id())
            && entry
                .resources()
                .all(|resource| self.permits_first_party_uri(&resource.source_id))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct VisibleSkillFile {
    pub(crate) uri: String,
    pub(crate) skill_uri: String,
    pub(crate) origin: String,
    pub(crate) digest: String,
    pub(crate) mime_type: Option<String>,
    pub(crate) content: VisibleSkillContent,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum VisibleSkillContent {
    Text(String),
    Blob(Vec<u8>),
}

impl VisibleSkillFile {
    #[cfg(test)]
    pub(crate) fn text(&self) -> Option<&str> {
        self.content.text()
    }
}

impl VisibleSkillContent {
    pub(crate) fn text(&self) -> Option<&str> {
        match self {
            Self::Text(text) => Some(text),
            Self::Blob(_) => None,
        }
    }

    pub(crate) fn encoded_blob(&self) -> Option<String> {
        match self {
            Self::Text(_) => None,
            Self::Blob(bytes) => Some(base64::engine::general_purpose::STANDARD.encode(bytes)),
        }
    }
}

pub(crate) async fn list_visible_skills(context: &SkillRegistryContext) -> SkillsListResult {
    list_visible_skills_bounded(context, None).await
}

/// Project the captured first-party generation with the caller's visibility.
/// This snapshot-only seam never consults an upstream or the live pool.
pub(crate) fn first_party_skill_listing(context: &SkillRegistryContext) -> SkillsListResult {
    let discovered = context.first_party.providers.discover();
    let mut artifact_entries_filtered = 0usize;
    let mut first_party_skills = Vec::with_capacity(discovered.len());
    for entry in discovered {
        if context.permits_first_party_entry(entry) {
            first_party_skills.push(provider_entry_to_wire(entry.clone()));
        } else {
            artifact_entries_filtered += 1;
        }
    }
    let listing = SkillsListResult {
        result_type: Default::default(),
        skills: first_party_skills,
        next_cursor: None,
        // SEP-2640 has no list-changed notification, so advertise a bounded
        // freshness hint rather than forcing clients to re-list on every turn.
        // Upstream TTLs folded in below may shorten this value further.
        ttl_ms: Some(FIRST_PARTY_SKILLS_LIST_TTL_MS),
        cache_scope: Some(
            if context.artifact_access.is_some()
                && context.first_party.providers.has_artifact_skills()
            {
                CACHE_SCOPE_PRIVATE
            } else {
                CACHE_SCOPE_PUBLIC
            }
            .to_string(),
        ),
        meta: None,
    };
    tracing::debug!(
        artifact_entries_filtered,
        "filtered first-party Artifact Skills"
    );

    listing
}

/// List caller-visible Skills while optionally bounding each proxied provider
/// before federation. Product paths that already own a small result budget
/// (notably query-driven Code Mode search) must pass it here rather than
/// truncating the fully materialized federated catalog afterward.
pub(crate) async fn list_visible_skills_bounded(
    context: &SkillRegistryContext,
    provider_max_items: Option<usize>,
) -> SkillsListResult {
    let mut listing = first_party_skill_listing(context);

    #[cfg(feature = "gateway")]
    {
        let proxied = proxied_skill_entries(context, provider_max_items).await;
        if !proxied.origins.is_empty() {
            listing.meta.get_or_insert_with(Default::default).insert(
                aggregate::SKILL_ORIGINS_META_KEY.into(),
                proxied.origins.into(),
            );
        }
        listing.absorb(
            proxied.entries,
            proxied.cache_scope.as_deref(),
            proxied.ttl_ms,
        );
        if proxied.unreachable_upstreams > 0 {
            listing.note_incomplete(
                "unreachableUpstreams",
                serde_json::Value::from(proxied.unreachable_upstreams),
            );
        }
        if proxied.excluded_count > 0 {
            listing.note_incomplete(
                "excludedSkills",
                serde_json::Value::from(proxied.excluded_count),
            );
        }
        if proxied.truncated {
            listing.note_incomplete("truncated", serde_json::Value::Bool(true));
        }
    }

    listing
}

/// Match already-authorized first-party metadata independently of remote search.
#[cfg(feature = "gateway")]
pub(crate) fn search_first_party_skills(
    context: &SkillRegistryContext,
    query: &str,
    limit: usize,
) -> SkillsListResult {
    let limit = limit.clamp(1, limits::MAX_SKILLS_PER_UPSTREAM);
    let mut listing = first_party_skill_listing(context);
    listing.skills = super::search::search_skill_entries(&listing.skills, query, limit)
        .into_iter()
        .map(|hit| hit.skill)
        .collect();

    listing
}

/// Query caller-visible Skills without letting non-matching entries from a
/// paginated upstream consume the result budget.
#[cfg(feature = "gateway")]
pub(crate) async fn search_visible_skills_bounded(
    context: &SkillRegistryContext,
    query: &str,
    limit: usize,
    mut on_progress: impl FnMut(SkillsListResult) + Send,
) -> SkillsListResult {
    let limit = limit.clamp(1, limits::MAX_SKILLS_PER_UPSTREAM);
    let first_party = search_first_party_skills(context, query, limit);
    let proxied = proxied_skill_search(context, query, limit, |proxied| {
        on_progress(merge_skill_search(first_party.clone(), proxied, limit));
    })
    .await;
    merge_skill_search(first_party, &proxied, limit)
}

#[cfg(feature = "gateway")]
fn merge_skill_search(
    mut listing: SkillsListResult,
    proxied: &ProxiedSkills,
    limit: usize,
) -> SkillsListResult {
    let mut first_party = std::mem::take(&mut listing.skills).into_iter();
    let mut upstream = proxied.entries.iter().cloned();
    // Keep both halves of the personal library searchable when either one can
    // fill the entire caller limit. Minted upstream URIs are distinct from
    // first-party URIs, so deterministic round-robin is sufficient here.
    while listing.skills.len() < limit {
        let before = listing.skills.len();
        if let Some(entry) = first_party.next() {
            listing.skills.push(entry);
        }
        if listing.skills.len() < limit
            && let Some(entry) = upstream.next()
        {
            listing.skills.push(entry);
        }
        if listing.skills.len() == before {
            break;
        }
    }
    if !proxied.origins.is_empty() {
        listing.meta.get_or_insert_with(Default::default).insert(
            aggregate::SKILL_ORIGINS_META_KEY.into(),
            serde_json::Value::Object(proxied.origins.clone()),
        );
    }
    listing.absorb(Vec::new(), proxied.cache_scope.as_deref(), proxied.ttl_ms);
    if proxied.unreachable_upstreams > 0 {
        listing.note_incomplete(
            "unreachableUpstreams",
            serde_json::Value::from(proxied.unreachable_upstreams),
        );
    }
    if proxied.truncated {
        listing.note_incomplete("truncated", serde_json::Value::Bool(true));
    }
    if proxied.incomplete_search_upstreams > 0 {
        listing.note_incomplete(
            "incompleteSearchUpstreams",
            serde_json::Value::from(proxied.incomplete_search_upstreams),
        );
    }
    listing
}

/// Return one bounded native SEP page. The cursor is opaque to callers and
/// bound to the captured first-party generation so a catalog refresh cannot
/// silently splice two generations into one traversal.
pub(crate) async fn list_visible_skills_page(
    context: &SkillRegistryContext,
    cursor: Option<&str>,
) -> Result<SkillsListResult, ToolError> {
    let snapshot = native_catalog_snapshot(context).await?;
    let mut page = if snapshot.packed_pages.is_empty() {
        snapshot.page(context, cursor)?
    } else {
        let snapshot = Arc::clone(&snapshot);
        let context = context.clone();
        let cursor = cursor.map(str::to_owned);
        tokio::task::spawn_blocking(move || snapshot.page(&context, cursor.as_deref()))
            .await
            .map_err(catalog_codec_error)??
    };
    page.ttl_ms = page.ttl_ms.map(|ttl| {
        ttl.saturating_sub(
            u64::try_from(snapshot.created.elapsed().as_millis()).unwrap_or(u64::MAX),
        )
    });
    Ok(page)
}

struct NativeCatalogSnapshot {
    listing: SkillsListResult,
    // Large catalogs retain independent compressed pages. Reading a continuation
    // inflates only its page and never re-mints the upstream manifests.
    packed_pages: Vec<Vec<u8>>,
    entry_count: usize,
    digest: String,
    created: std::time::Instant,
}

impl NativeCatalogSnapshot {
    fn new(
        mut listing: SkillsListResult,
        digest: String,
        created: std::time::Instant,
    ) -> Result<(Self, usize), ToolError> {
        use flate2::{Compression, write::DeflateEncoder};
        let entry_count = listing.skills.len();
        let metadata_bytes = serde_json::to_vec(&listing.meta)
            .map_err(catalog_codec_error)?
            .len()
            + 256;
        let mut bytes = metadata_bytes;
        let mut packed_pages = Vec::new();
        for page in listing.skills.chunks(NATIVE_SKILLS_LIST_PAGE_SIZE) {
            bytes =
                bytes.saturating_add(serde_json::to_vec(page).map_err(catalog_codec_error)?.len());
        }
        if bytes > NATIVE_CATALOG_CACHE_BYTES / 4 || entry_count > NATIVE_CATALOG_CACHE_ENTRIES / 4
        {
            bytes = metadata_bytes;
            for page in listing.skills.chunks(NATIVE_SKILLS_LIST_PAGE_SIZE) {
                let mut encoder = DeflateEncoder::new(Vec::new(), Compression::fast());
                serde_json::to_writer(&mut encoder, page).map_err(catalog_codec_error)?;
                let packed = encoder.finish().map_err(catalog_codec_error)?;
                bytes = bytes.saturating_add(packed.len() + size_of::<Vec<u8>>());
                packed_pages.push(packed);
            }
            listing.skills = Vec::new();
        }
        Ok((
            Self {
                listing,
                packed_pages,
                entry_count,
                digest,
                created,
            },
            bytes,
        ))
    }

    fn page(
        &self,
        context: &SkillRegistryContext,
        cursor: Option<&str>,
    ) -> Result<SkillsListResult, ToolError> {
        if self.packed_pages.is_empty() {
            return paginate_visible_skills_with_digest(
                context,
                &self.listing,
                cursor,
                &self.digest,
            );
        }
        let offset = cursor
            .map(|value| decode_list_cursor(context, &self.digest, value))
            .transpose()?
            .unwrap_or(0);
        if offset >= self.entry_count || !offset.is_multiple_of(NATIVE_SKILLS_LIST_PAGE_SIZE) {
            return Err(invalid_cursor(
                "skills/list cursor is outside the current catalog",
            ));
        }
        let mut page = self.listing.clone();
        page.skills = Self::unpack(&self.packed_pages[offset / NATIVE_SKILLS_LIST_PAGE_SIZE])?;
        restrict_page_origins(&mut page);
        let end = offset + page.skills.len();
        page.next_cursor =
            (end < self.entry_count).then(|| encode_list_cursor(context, &self.digest, end));
        Ok(page)
    }

    fn unpack(bytes: &[u8]) -> Result<Vec<SkillEntry>, ToolError> {
        serde_json::from_reader(flate2::read::DeflateDecoder::new(bytes))
            .map_err(catalog_codec_error)
    }
}

fn catalog_codec_error(_: impl std::fmt::Display) -> ToolError {
    ToolError::Sdk {
        sdk_kind: "serialization_error".into(),
        message: "Skill catalog could not be serialized".into(),
    }
}

pub(crate) async fn cached_skill_listing(
    context: &SkillRegistryContext,
) -> Result<SkillsListResult, ToolError> {
    let snapshot = native_catalog_snapshot(context).await?;
    if snapshot.packed_pages.is_empty() {
        return Ok(snapshot.listing.clone());
    }
    tokio::task::spawn_blocking(move || {
        let mut listing = snapshot.listing.clone();
        for page in &snapshot.packed_pages {
            listing.skills.extend(NativeCatalogSnapshot::unpack(page)?);
        }
        Ok(listing)
    })
    .await
    .map_err(catalog_codec_error)?
}

struct NativeCatalogCacheEntry {
    key: String,
    snapshot: Arc<NativeCatalogSnapshot>,
    bytes: usize,
    _first_party: std::sync::Weak<FirstPartyGeneration>,
    // Weak pointers keep identities allocated without retaining retired pools.
    #[cfg(feature = "gateway")]
    _pool: Option<std::sync::Weak<UpstreamPool>>,
}

static NATIVE_CATALOG_CACHE: LazyLock<
    std::sync::Mutex<std::collections::VecDeque<NativeCatalogCacheEntry>>,
> = LazyLock::new(|| std::sync::Mutex::new(std::collections::VecDeque::new()));
const NATIVE_CATALOG_CACHE_BYTES: usize = 8 * 1024 * 1024;
const NATIVE_CATALOG_CACHE_ENTRIES: usize = 16_384;

struct NativeCatalogIdentity {
    key: String,
    ttl_ms: u64,
    #[cfg(feature = "gateway")]
    pool: Option<std::sync::Weak<UpstreamPool>>,
}

#[cfg_attr(
    not(feature = "gateway"),
    allow(unused_mut, reason = "federated identities append provider components")
)]
async fn native_catalog_identity(context: &SkillRegistryContext) -> Option<NativeCatalogIdentity> {
    let mut components = vec![format!(
        "{:p}:{}:{}:{:?}:{:?}",
        Arc::as_ptr(&context.first_party),
        context.generation_id(),
        context.first_party.digest,
        context.scope,
        context.artifact_access
    )];
    let mut ttl_ms = FIRST_PARTY_SKILLS_LIST_TTL_MS;
    #[cfg(feature = "gateway")]
    let mut pool_guard = None;
    #[cfg(feature = "gateway")]
    if let Some(manager) = context.manager.as_deref() {
        let mut configs = manager
            .current_config()
            .await
            .upstream
            .into_iter()
            .filter(|config| {
                config.enabled && config.proxy_skills && context.scope.allows_upstream(&config.name)
            })
            .collect::<Vec<_>>();
        configs.sort_by(|left, right| left.name.cmp(&right.name));
        if !configs.is_empty() {
            let pool = manager.current_pool().await?;
            components.push(format!("{:p}", Arc::as_ptr(&pool)));
            pool_guard = Some(Arc::downgrade(&pool));
            let subject = context.scope.subject().map(str::to_string);
            let identities = stream::iter(configs)
                .map(|config| {
                    let pool = Arc::clone(&pool);
                    let subject = subject.clone();
                    async move {
                        let provider =
                            SepSkillProvider::new(Arc::clone(&pool), config.clone(), subject);
                        let (revision, remaining) =
                            provider.catalog_revision().await.unwrap_or_default();
                        let origin =
                            origin_meta(&config.name, &pool, context.scope.tool_access()).await;
                        let config_digest =
                            labby_runtime::artifacts::canonical_json::digest(&config).ok()?;
                        Some((config.name, revision, remaining, config_digest, origin))
                    }
                })
                .buffer_unordered(8)
                .collect::<Vec<_>>()
                .await;
            let mut identities = identities.into_iter().collect::<Option<Vec<_>>>()?;
            identities.sort_by(|left, right| left.0.cmp(&right.0));
            for (name, revision, remaining, config_digest, origin) in identities {
                ttl_ms = ttl_ms.min(u64::try_from(remaining.as_millis()).unwrap_or(u64::MAX));
                components.push(format!(
                    "{name}:{revision}:{config_digest}:{}",
                    serde_json::to_string(&origin).ok()?
                ));
            }
        }
    }
    Some(NativeCatalogIdentity {
        key: labby_runtime::artifacts::canonical_json::digest(&components).ok()?,
        ttl_ms,
        #[cfg(feature = "gateway")]
        pool: pool_guard,
    })
}

async fn native_catalog_snapshot(
    context: &SkillRegistryContext,
) -> Result<Arc<NativeCatalogSnapshot>, ToolError> {
    let started = std::time::Instant::now();
    let identity = native_catalog_identity(context).await;
    if let Some(identity) = &identity {
        let mut cache = NATIVE_CATALOG_CACHE
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        cache.retain(|entry| {
            entry.snapshot.created.elapsed().as_millis()
                < u128::from(FIRST_PARTY_SKILLS_LIST_TTL_MS)
        });
        if let Some(index) = cache.iter().position(|entry| entry.key == identity.key) {
            let entry = cache.remove(index).expect("located cache entry");
            let snapshot = Arc::clone(&entry.snapshot);
            cache.push_back(entry);
            tracing::debug!(
                cache_hit = true,
                elapsed_ms = started.elapsed().as_millis(),
                "native Skill catalog page snapshot"
            );
            return Ok(snapshot);
        }
    }
    let mut listing = list_visible_skills(context).await;
    if let Some(identity) = &identity {
        listing.ttl_ms = Some(
            listing
                .ttl_ms
                .unwrap_or(identity.ttl_ms)
                .min(identity.ttl_ms),
        );
    }
    let (snapshot, bytes) = tokio::task::spawn_blocking(move || {
        let digest = catalog_digest(&listing)?;
        NativeCatalogSnapshot::new(listing, digest, started)
    })
    .await
    .map_err(catalog_codec_error)??;
    let snapshot = Arc::new(snapshot);
    // Recheck after assembly: a concurrent refresh must not publish a listing
    // under the revision of the previous immutable upstream catalog.
    if let Some(identity) = identity
        && native_catalog_identity(context)
            .await
            .is_some_and(|current| current.key == identity.key)
    {
        if bytes <= NATIVE_CATALOG_CACHE_BYTES {
            let mut cache = NATIVE_CATALOG_CACHE
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            cache.retain(|entry| entry.key != identity.key);
            while cache
                .iter()
                .map(|entry| entry.bytes)
                .sum::<usize>()
                .saturating_add(bytes)
                > NATIVE_CATALOG_CACHE_BYTES
            {
                cache.pop_front();
            }
            cache.push_back(NativeCatalogCacheEntry {
                key: identity.key,
                snapshot: Arc::clone(&snapshot),
                bytes,
                _first_party: Arc::downgrade(&context.first_party),
                #[cfg(feature = "gateway")]
                _pool: identity.pool,
            });
        }
    }
    tracing::debug!(
        cache_hit = false,
        elapsed_ms = started.elapsed().as_millis(),
        skills = snapshot.entry_count,
        "native Skill catalog page snapshot"
    );
    Ok(snapshot)
}

fn catalog_digest(listing: &SkillsListResult) -> Result<String, ToolError> {
    labby_runtime::artifacts::canonical_json::digest(&(
        &listing.skills,
        listing
            .meta
            .as_ref()
            .and_then(|m| m.get(aggregate::SKILL_ORIGINS_META_KEY)),
    ))
    .map_err(|_| ToolError::Sdk {
        sdk_kind: "serialization_error".to_owned(),
        message: "Skill catalog could not be serialized".to_owned(),
    })
}

#[cfg(test)]
fn paginate_visible_skills(
    context: &SkillRegistryContext,
    listing: SkillsListResult,
    cursor: Option<&str>,
) -> Result<SkillsListResult, ToolError> {
    let digest = catalog_digest(&listing)?;
    paginate_visible_skills_with_digest(context, &listing, cursor, &digest)
}

fn paginate_visible_skills_with_digest(
    context: &SkillRegistryContext,
    listing: &SkillsListResult,
    cursor: Option<&str>,
    digest: &str,
) -> Result<SkillsListResult, ToolError> {
    let offset = match cursor {
        None => 0,
        Some(cursor) => decode_list_cursor(context, digest, cursor)?,
    };
    if offset > listing.skills.len() {
        return Err(invalid_cursor(
            "skills/list cursor is outside the current catalog",
        ));
    }
    let end = offset
        .saturating_add(NATIVE_SKILLS_LIST_PAGE_SIZE)
        .min(listing.skills.len());
    let total = listing.skills.len();
    let skills = listing.skills[offset..end].to_vec();
    let mut page = SkillsListResult {
        result_type: listing.result_type,
        skills,
        next_cursor: (end < total).then(|| encode_list_cursor(context, digest, end)),
        ttl_ms: listing.ttl_ms,
        cache_scope: listing.cache_scope.clone(),
        meta: listing.meta.clone(),
    };
    restrict_page_origins(&mut page);
    Ok(page)
}

fn restrict_page_origins(page: &mut SkillsListResult) {
    if let Some(origins) = page
        .meta
        .as_mut()
        .and_then(|m| m.get_mut(aggregate::SKILL_ORIGINS_META_KEY))
        .and_then(serde_json::Value::as_object_mut)
    {
        let labels = page
            .skills
            .iter()
            .filter_map(SkillEntry::origin)
            .collect::<BTreeSet<_>>();
        origins.retain(|label, _| labels.contains(label));
    }
}

fn encode_list_cursor(context: &SkillRegistryContext, digest: &str, offset: usize) -> String {
    format!("v2:{}:{digest}:{offset}", context.generation_id())
}

fn decode_list_cursor(
    context: &SkillRegistryContext,
    digest: &str,
    cursor: &str,
) -> Result<usize, ToolError> {
    let expected_prefix = format!("v2:{}:{digest}", context.generation_id());
    if let Some((prefix, offset)) = cursor.rsplit_once(':') {
        if prefix == expected_prefix {
            if let Ok(offset) = offset.parse() {
                return Ok(offset);
            }
        }
    }
    Err(invalid_cursor("skills/list cursor is invalid or stale"))
}

/// Match the error classification used by the other MCP list methods.
pub(super) fn invalid_cursor(message: &str) -> ToolError {
    ToolError::Sdk {
        sdk_kind: "invalid_cursor".to_owned(),
        message: message.to_owned(),
    }
}

pub(crate) async fn get_visible_skill(
    context: &SkillRegistryContext,
    uri: &str,
) -> Result<Option<SkillEntry>, ToolError> {
    let started = std::time::Instant::now();
    // A supporting-file URI resolves to its owning skill, but `skills/get`
    // answers only for the skill's own URI: record the miss, not a get.
    let resolved = resolve_visible_skill_unrecorded(context, uri)
        .await
        .map(|entry| entry.filter(|entry| entry.uri == uri));
    record_skill_get(context, uri, &resolved, started).await;
    resolved
}

/// Resolve the skill that owns `uri`, recording a `skill.get` use.
pub(crate) async fn resolve_visible_skill(
    context: &SkillRegistryContext,
    uri: &str,
) -> Result<Option<SkillEntry>, ToolError> {
    let started = std::time::Instant::now();
    let resolved = resolve_visible_skill_unrecorded(context, uri).await;
    record_skill_get(context, uri, &resolved, started).await;
    resolved
}

async fn record_skill_get(
    context: &SkillRegistryContext,
    uri: &str,
    resolved: &Result<Option<SkillEntry>, ToolError>,
    started: std::time::Instant,
) {
    let (skill_uri, outcome) = match resolved {
        Ok(Some(entry)) => (Some(entry.uri.as_str()), "ok"),
        Ok(None) => (None, "not_found"),
        Err(error) => (None, error.kind()),
    };
    record_skill_use(context, "skill.get", skill_uri, uri, outcome, started).await;
}

/// Record one skill use.
///
/// A resolved use is counted under its origin and skill path (the URI path
/// without `/SKILL.md`, so same-named skills in different folders stay
/// apart). A lookup that resolved nothing names only what the caller typed,
/// so it is counted under the placeholder name, and only for an origin that
/// exists: otherwise any reader could mint unbounded usage rows. Malformed
/// URIs are invalid input, not a use. A context without a gateway manager has
/// no usage store.
#[cfg(feature = "gateway")]
async fn record_skill_use(
    context: &SkillRegistryContext,
    operation: &'static str,
    resolved_skill_uri: Option<&str>,
    requested_uri: &str,
    outcome: &str,
    started: std::time::Instant,
) {
    let Some(manager) = context.manager.as_deref() else {
        return;
    };
    let elapsed = started.elapsed();
    let Ok(parsed) = parse_skill_uri(resolved_skill_uri.unwrap_or(requested_uri)) else {
        return;
    };
    let origin = parsed.origin();
    let upstream = if origin == labby_gateway::usage::LABBY_ORIGIN {
        None
    } else {
        manager.upstream_config(origin).await
    };
    let name = if resolved_skill_uri.is_some() {
        let path = parsed.path();
        path.strip_suffix("/SKILL.md").unwrap_or(path)
    } else {
        if origin != labby_gateway::usage::LABBY_ORIGIN && upstream.is_none() {
            return;
        }
        labby_gateway::usage::UNRESOLVED_NAME
    };
    // The pool runs a federated skill on a per-subject connection exactly
    // when the upstream uses OAuth and the caller has a subject.
    let subject_scoped = upstream
        .as_ref()
        .is_some_and(|config| config.oauth.is_some())
        && context.scope.subject().is_some();
    manager.record_capability_use(labby_gateway::gateway::manager::CapabilityUse {
        capability: labby_gateway::usage::CAPABILITY_SKILLS,
        operation,
        origin,
        name,
        outcome,
        elapsed,
        subject_scoped,
    });
}

#[cfg(not(feature = "gateway"))]
async fn record_skill_use(
    _context: &SkillRegistryContext,
    _operation: &'static str,
    _resolved_skill_uri: Option<&str>,
    _requested_uri: &str,
    _outcome: &str,
    _started: std::time::Instant,
) {
}

async fn resolve_visible_skill_unrecorded(
    context: &SkillRegistryContext,
    uri: &str,
) -> Result<Option<SkillEntry>, ToolError> {
    if let Some(entry) = context.first_party.providers.find(uri) {
        return Ok(context
            .permits_first_party_entry(entry)
            .then(|| provider_entry_to_wire(entry.clone())));
    }

    // URI validity is part of the Skills contract even when gateway federation
    // is not compiled in. Keep standalone Skills builds aligned with gateway
    // builds instead of treating malformed identifiers as missing resources.
    let parsed = parse_skill_uri(uri).map_err(|error| ToolError::InvalidParam {
        message: error.user_message().to_string(),
        param: "uri".to_string(),
    })?;

    #[cfg(feature = "gateway")]
    {
        let origin = parsed.origin().to_string();
        if !context.scope.allows_upstream(&origin) {
            return Ok(None);
        }
        let Some(manager) = context.manager.as_deref() else {
            return Err(ToolError::Sdk {
                sdk_kind: "runtime_unavailable".into(),
                message: "gateway runtime is unavailable while resolving a skill".into(),
            });
        };
        let Some(config) = manager.upstream_config(&origin).await else {
            return Ok(None);
        };
        if !config.enabled || !config.proxy_skills {
            return Ok(None);
        }
        let pool = manager.current_pool().await.ok_or_else(|| ToolError::Sdk {
            sdk_kind: "runtime_unavailable".into(),
            message: "gateway runtime is unavailable while resolving a skill".into(),
        })?;
        let provider = SepSkillProvider::new(
            Arc::clone(&pool),
            config.clone(),
            context.scope.subject().map(str::to_string),
        );
        if let Some(upstream_uri) = parsed.upstream_uri_for_origin(&config.name)
            && labby_runtime::skills::parse_skill_resource_uri(&upstream_uri)
                .is_ok_and(|uri| uri.skill_md_parts().is_some())
        {
            let fetched = match provider
                .get(&SkillGetRequest {
                    id: SkillId::new(provider.id().clone(), upstream_uri),
                    deadline: SkillProviderDeadline::default(),
                })
                .await
            {
                Ok(result) => result,
                Err(SkillProviderError::SkillNotFound) => return Ok(None),
                Err(error) => return Err(provider_error_to_tool(error)),
            };
            let meta = origin_meta(&origin, &pool, context.scope.tool_access()).await;
            let candidate =
                aggregate::mint_proxied_entry(&config.name, fetched.skill.validated(), Some(&meta));
            return Ok(candidate.filter(|entry| entry.uri == uri));
        }
        let Some(upstream_uri) = parsed.upstream_uri_for_origin(&origin) else {
            return Ok(None);
        };
        let validated = provider
            .listed_owners_for_resource(&upstream_uri)
            .await
            .map_err(provider_error_to_tool)?
            .into_iter()
            .map(SkillProviderEntry::into_validated)
            .collect::<Vec<_>>();
        let meta = origin_meta(&origin, &pool, context.scope.tool_access()).await;
        let minted = aggregate::mint_proxied_entries(&config, &validated, Some(&meta));
        if let Some(entry) = minted.entries.iter().find(|entry| entry.uri == uri) {
            return Ok(Some(entry.clone()));
        }

        // A URI already owned by a collision-excluded skill stays poisoned.
        // Do not let an inconsistent `skills/get` response resurrect it.
        if minted.excludes_uri(uri) {
            return Ok(None);
        }

        let mut listed_owners = minted.entries.iter().filter(|entry| {
            entry
                .resources
                .iter()
                .flatten()
                .any(|resource| resource.uri == uri)
        });
        if let Some(owner) = listed_owners.next() {
            return Ok(listed_owners.next().is_none().then(|| owner.clone()));
        }

        if let Some(cached) = provider.cached_owner_for_resource(&upstream_uri).await {
            let Some(entry) =
                aggregate::mint_proxied_entry(&config.name, cached.validated(), Some(&meta))
            else {
                return Ok(None);
            };
            if !minted.conflicts_with(&entry) {
                return Ok(Some(entry));
            }
            return Ok(None);
        }
        return Ok(None);
    }

    #[cfg(not(feature = "gateway"))]
    {
        drop(parsed);
        Ok(None)
    }
}

/// Read one skill file, recording `skill.read` for a SKILL.md and
/// `skill.file.read` for a supporting file, both under the owning skill.
pub(crate) async fn read_visible_skill_file(
    context: &SkillRegistryContext,
    uri: &str,
) -> Result<VisibleSkillFile, ToolError> {
    let started = std::time::Instant::now();
    let read = read_visible_skill_file_unrecorded(context, uri).await;
    let (is_skill_md, skill_uri, outcome) = match &read {
        Ok(file) => (
            file.uri == file.skill_uri,
            Some(file.skill_uri.as_str()),
            "ok",
        ),
        Err(error) => (
            parse_skill_uri(uri).is_ok_and(|parsed| parsed.is_skill_md()),
            None,
            error.kind(),
        ),
    };
    let operation = if is_skill_md {
        "skill.read"
    } else {
        "skill.file.read"
    };
    record_skill_use(context, operation, skill_uri, uri, outcome, started).await;
    read
}

async fn read_visible_skill_file_unrecorded(
    context: &SkillRegistryContext,
    uri: &str,
) -> Result<VisibleSkillFile, ToolError> {
    let first_party_owners = context.first_party.providers.find_all(uri);
    if let Some(provider_entry) = first_party_owners.first().copied() {
        if !context.permits_first_party_uri(uri) {
            return Err(unknown_file(uri));
        }
        let entry = &provider_entry.validated().entry;
        let resource = entry
            .resources
            .as_ref()
            .and_then(|resources| resources.iter().find(|resource| resource.uri == uri))
            .cloned()
            .ok_or_else(|| stale_manifest(uri))?;
        if first_party_owners.iter().skip(1).any(|owner| {
            owner
                .validated()
                .entry
                .resources
                .as_ref()
                .and_then(|resources| resources.iter().find(|candidate| candidate.uri == uri))
                != Some(&resource)
        }) {
            return Err(stale_manifest(uri));
        }
        let verified = context
            .first_party
            .providers
            .read(&provider_entry, uri, limits::MAX_SKILL_RESOURCE_BYTES)
            .await
            .map_err(first_party_provider_error_to_tool)?;
        let content = match String::from_utf8(verified.bytes) {
            Ok(text) => VisibleSkillContent::Text(text),
            Err(error) => VisibleSkillContent::Blob(error.into_bytes()),
        };
        return Ok(VisibleSkillFile {
            uri: uri.to_string(),
            skill_uri: entry.uri.clone(),
            origin: labby_runtime::skills::FIRST_PARTY_ORIGIN.to_string(),
            digest: resource.digest,
            mime_type: (entry.uri == uri)
                .then(|| labby_runtime::skills::SKILL_MD_MIME_TYPE.to_string()),
            content,
        });
    }

    #[cfg(feature = "gateway")]
    {
        // Parse and authorize the encoded origin before discovery. A read of one
        // proxied file must depend only on its owning upstream, never on the
        // health or latency of unrelated upstreams in the gateway.
        let parsed = parse_skill_uri(uri).map_err(|error| ToolError::InvalidParam {
            message: error.user_message().to_string(),
            param: "uri".to_string(),
        })?;
        let origin = parsed.origin().to_string();
        if !context.scope.allows_upstream(&origin) {
            return Err(unknown_file(uri));
        }
        let manager = context
            .manager
            .as_deref()
            .ok_or_else(|| unknown_file(uri))?;
        let config = manager
            .upstream_config(&origin)
            .await
            .filter(|config| config.enabled && config.proxy_skills)
            .ok_or_else(|| unknown_file(uri))?;
        let pool = manager.current_pool().await.ok_or_else(|| ToolError::Sdk {
            sdk_kind: "runtime_unavailable".to_string(),
            message: "gateway runtime is unavailable while reading a skill file".to_string(),
        })?;
        let upstream_uri = parsed
            .upstream_uri_for_origin(&origin)
            .ok_or_else(|| unknown_file(uri))?;
        let provider = SepSkillProvider::new(
            Arc::clone(&pool),
            config.clone(),
            context.scope.subject().map(str::to_string),
        );

        // Discover only the encoded origin. This is sufficient to establish
        // manifest ownership for listed supporting files and preserves the
        // existing collision checks without a gateway-wide fan-out.
        let validated = provider
            .listed_owners_for_resource(&upstream_uri)
            .await
            .map_err(provider_error_to_tool)?
            .into_iter()
            .map(SkillProviderEntry::into_validated)
            .collect::<Vec<_>>();
        let minted = aggregate::mint_proxied_entries(&config, &validated, None);
        if minted.excludes_uri(uri) {
            return Err(unknown_file(uri));
        }
        let mut owners = minted
            .entries
            .iter()
            .filter(|entry| {
                entry
                    .resources
                    .as_ref()
                    .is_some_and(|resources| resources.iter().any(|resource| resource.uri == uri))
            })
            .cloned()
            .collect::<Vec<_>>();

        // A directly fetched skill may not be present in the listing. Reuse a
        // cached direct owner when available, and for a SKILL.md URI fall back
        // to the SEP-required direct skills/get path. Supporting files cannot
        // infer an unlisted owner's manifest unless that owner was previously
        // fetched, so absence remains fail-closed.
        if owners.is_empty()
            && let Some(cached) = provider.cached_owner_for_resource(&upstream_uri).await
            && let Some(candidate) =
                aggregate::mint_proxied_entry(&config.name, cached.validated(), None)
            && !minted.conflicts_with(&candidate)
            && candidate
                .resources
                .as_ref()
                .is_some_and(|resources| resources.iter().any(|resource| resource.uri == uri))
        {
            owners.push(candidate);
        }
        if owners.is_empty() {
            let upstream_skill_uri = labby_runtime::skills::parse_skill_resource_uri(&upstream_uri)
                .map_err(|error| ToolError::InvalidParam {
                    message: error.user_message().to_string(),
                    param: "uri".to_string(),
                })?;
            if upstream_skill_uri.skill_md_parts().is_some() {
                let fetched = match provider
                    .get(&SkillGetRequest {
                        id: SkillId::new(provider.id().clone(), upstream_uri.clone()),
                        deadline: SkillProviderDeadline::default(),
                    })
                    .await
                {
                    Ok(result) => result.skill.into_validated(),
                    Err(SkillProviderError::SkillNotFound) => return Err(unknown_file(uri)),
                    Err(error) => return Err(provider_error_to_tool(error)),
                };
                if let Some(candidate) = aggregate::mint_proxied_entry(&config.name, &fetched, None)
                    && !minted.conflicts_with(&candidate)
                    && candidate.resources.as_ref().is_some_and(|resources| {
                        resources.iter().any(|resource| resource.uri == uri)
                    })
                {
                    owners.push(candidate);
                }
            }
        }

        let entry = owners.first().cloned().ok_or_else(|| unknown_file(uri))?;
        let expected_resource = entry
            .resources
            .as_ref()
            .and_then(|resources| resources.iter().find(|resource| resource.uri == uri))
            .ok_or_else(|| stale_manifest(uri))?;
        if owners.iter().skip(1).any(|owner| {
            owner
                .resources
                .as_ref()
                .and_then(|resources| resources.iter().find(|resource| resource.uri == uri))
                != Some(expected_resource)
        }) {
            return Err(stale_manifest(uri));
        }
        let resource = expected_resource.clone();
        let skill_source_id = parse_skill_uri(&entry.uri)
            .ok()
            .and_then(|uri| uri.upstream_uri_for_origin(&origin))
            .ok_or_else(|| stale_manifest(uri))?;
        let verified = provider
            .read_resource(&SkillResourceReadRequest {
                skill_id: SkillId::new(provider.id().clone(), skill_source_id),
                resource_id: upstream_uri,
                max_bytes: limits::MAX_SKILL_RESOURCE_BYTES,
                deadline: SkillProviderDeadline::default(),
            })
            .await
            .map_err(provider_error_to_tool)?;
        let content = match verified.representation {
            labby_runtime::skills::SkillResourceRepresentation::Text => {
                let text = String::from_utf8(verified.bytes).map_err(|_| ToolError::Sdk {
                    sdk_kind: "invalid_encoding".to_string(),
                    message: "verified MCP text skill resource was not UTF-8".into(),
                })?;
                VisibleSkillContent::Text(text)
            }
            labby_runtime::skills::SkillResourceRepresentation::Blob => {
                VisibleSkillContent::Blob(verified.bytes)
            }
        };
        let is_skill_md = entry.uri == uri;
        return Ok(VisibleSkillFile {
            uri: uri.to_string(),
            skill_uri: entry.uri,
            origin,
            digest: resource.digest,
            mime_type: if is_skill_md {
                Some(labby_runtime::skills::SKILL_MD_MIME_TYPE.to_string())
            } else {
                verified.media_type
            },
            content,
        });
    }

    #[cfg(not(feature = "gateway"))]
    {
        Err(unknown_file(uri))
    }
}

fn provider_entry_to_wire(skill: SkillProviderEntry) -> SkillEntry {
    skill.into_validated().entry
}

fn first_party_provider_error_to_tool(error: SkillProviderError) -> ToolError {
    provider_error_with_failure_kind(error, "provider_error")
}

fn provider_error_with_failure_kind(
    error: SkillProviderError,
    provider_failure_kind: &'static str,
) -> ToolError {
    let sdk_kind = match error {
        SkillProviderError::InvalidRequest { .. } | SkillProviderError::WrongProvider => {
            "invalid_param"
        }
        SkillProviderError::SkillNotFound | SkillProviderError::ResourceNotFound => "not_found",
        SkillProviderError::ManifestStale => labby_runtime::skills::KIND_SKILL_MANIFEST_STALE,
        SkillProviderError::DeadlineExceeded => "timeout",
        SkillProviderError::LimitExceeded { .. } => "response_too_large",
        SkillProviderError::Integrity { .. } => labby_runtime::skills::KIND_SKILL_DIGEST_MISMATCH,
        SkillProviderError::RateLimited { .. } => "rate_limited",
        SkillProviderError::Unavailable { .. } | SkillProviderError::Provider { .. } => {
            provider_failure_kind
        }
    };
    ToolError::Sdk {
        sdk_kind: sdk_kind.to_string(),
        message: error.to_string(),
    }
}

fn unknown_file(uri: &str) -> ToolError {
    ToolError::Sdk {
        sdk_kind: "not_found".to_string(),
        message: format!("'{uri}' is not a skill file this caller can access"),
    }
}

fn stale_manifest(uri: &str) -> ToolError {
    ToolError::Sdk {
        sdk_kind: labby_runtime::skills::KIND_SKILL_MANIFEST_STALE.to_string(),
        message: format!("the current skill manifest does not bind '{uri}'"),
    }
}

#[cfg(feature = "gateway")]
#[derive(Debug, Default)]
struct ProxiedSkills {
    entries: Vec<SkillEntry>,
    origins: serde_json::Map<String, serde_json::Value>,
    excluded_uris: BTreeSet<String>,
    unreachable_upstreams: usize,
    excluded_count: usize,
    truncated: bool,
    incomplete_search_upstreams: usize,
    cache_scope: Option<String>,
    ttl_ms: Option<u64>,
}

#[cfg(feature = "gateway")]
impl ProxiedSkills {
    fn take_origin_tools(
        &mut self,
        origin: &str,
        meta: &mut serde_json::Map<String, serde_json::Value>,
    ) {
        if let Some(tools) = meta
            .get_mut(aggregate::SKILL_ORIGIN_META_KEY)
            .and_then(serde_json::Value::as_object_mut)
            .and_then(|block| block.remove("reachableTools"))
        {
            self.origins.insert(origin.to_owned(), tools);
        }
    }
}

#[cfg(feature = "gateway")]
fn unavailable_proxied_skills(upstream_count: usize) -> ProxiedSkills {
    ProxiedSkills {
        unreachable_upstreams: upstream_count,
        cache_scope: (upstream_count > 0).then(|| CACHE_SCOPE_PRIVATE.to_string()),
        ..ProxiedSkills::default()
    }
}

#[cfg(feature = "gateway")]
async fn proxied_skill_entries(
    context: &SkillRegistryContext,
    provider_max_items: Option<usize>,
) -> ProxiedSkills {
    let Some(manager) = context.manager.as_deref() else {
        return ProxiedSkills::default();
    };
    let configs = manager
        .current_config()
        .await
        .upstream
        .into_iter()
        .filter(|config| config.enabled && config.proxy_skills)
        .filter(|config| context.scope.allows_upstream(&config.name))
        .collect::<Vec<_>>();
    let Some(pool) = manager.current_pool().await else {
        if !configs.is_empty() {
            tracing::warn!(
                surface = "dispatch",
                service = "skills",
                upstream_count = configs.len(),
                "gateway runtime unavailable while listing configured Skill upstreams"
            );
        }
        return unavailable_proxied_skills(configs.len());
    };

    let subject = context.scope.subject().map(str::to_string);
    let mut results = stream::iter(configs)
        .map(|config| {
            let pool = Arc::clone(&pool);
            let subject = subject.clone();
            async move {
                let provider = SepSkillProvider::new(Arc::clone(&pool), config.clone(), subject);
                let request =
                    provider_max_items.map_or_else(SkillDiscoverRequest::default, |max_items| {
                        SkillDiscoverRequest {
                            max_items: max_items.clamp(1, limits::MAX_SKILLS_PER_UPSTREAM),
                            ..SkillDiscoverRequest::default()
                        }
                    });
                let result = provider.discover(&request).await;
                (config, result)
            }
        })
        .buffer_unordered(8)
        .collect::<Vec<_>>()
        .await;
    results.sort_by(|(left, _), (right, _)| left.name.cmp(&right.name));

    let mut aggregated = ProxiedSkills::default();
    if !results.is_empty() {
        aggregated.cache_scope = Some(CACHE_SCOPE_PRIVATE.to_string());
    }
    for (config, result) in results {
        match result {
            Ok(discovered) => {
                aggregated.excluded_count += discovered.excluded_count;
                aggregated.truncated |= discovered.truncated;
                let ttl_ms = discovered
                    .ttl
                    .and_then(|ttl| u64::try_from(ttl.as_millis()).ok());
                aggregated.ttl_ms = min_ttl(aggregated.ttl_ms, ttl_ms);
                let mut meta = origin_meta(&config.name, &pool, context.scope.tool_access()).await;
                aggregated.take_origin_tools(&config.name, &mut meta);
                let validated = discovered
                    .skills
                    .into_iter()
                    .map(SkillProviderEntry::into_validated)
                    .collect::<Vec<_>>();
                let minted = aggregate::mint_proxied_entries(&config, &validated, Some(&meta));
                aggregated.excluded_count += minted.excluded_count;
                aggregated.excluded_uris.extend(minted.excluded_uris);
                aggregated.entries.extend(minted.entries);
            }
            Err(error) => {
                aggregated.unreachable_upstreams += 1;
                tracing::warn!(
                    upstream = %config.name,
                    error = %error,
                    "skipping an upstream while aggregating skills"
                );
            }
        }
    }
    aggregated
}

#[cfg(feature = "gateway")]
async fn proxied_skill_search(
    context: &SkillRegistryContext,
    query: &str,
    limit: usize,
    mut on_progress: impl FnMut(&ProxiedSkills) + Send,
) -> ProxiedSkills {
    let Some(manager) = context.manager.as_deref() else {
        return ProxiedSkills::default();
    };
    let configs = manager
        .current_config()
        .await
        .upstream
        .into_iter()
        .filter(|config| config.enabled && config.proxy_skills)
        .filter(|config| context.scope.allows_upstream(&config.name))
        .collect::<Vec<_>>();
    let Some(pool) = manager.current_pool().await else {
        return unavailable_proxied_skills(configs.len());
    };
    let subject = context.scope.subject().map(str::to_string);
    let has_upstreams = !configs.is_empty();
    let mut results = stream::iter(configs)
        .map(|config| {
            let pool = Arc::clone(&pool);
            let subject = subject.clone();
            async move {
                let provider = SepSkillProvider::new(Arc::clone(&pool), config.clone(), subject);
                (config, provider.search(query, limit).await)
            }
        })
        .buffer_unordered(8);

    let mut aggregated = ProxiedSkills::default();
    if has_upstreams {
        aggregated.cache_scope = Some(CACHE_SCOPE_PRIVATE.to_string());
    }
    let mut completed = BTreeMap::new();
    while let Some((config, result)) = results.next().await {
        match result {
            Ok(entries) => {
                aggregated.incomplete_search_upstreams += usize::from(entries.incomplete);
                let mut meta = origin_meta(&config.name, &pool, context.scope.tool_access()).await;
                aggregated.take_origin_tools(&config.name, &mut meta);
                let validated = entries
                    .skills
                    .into_iter()
                    .map(SkillProviderEntry::into_validated)
                    .collect::<Vec<_>>();
                let minted = aggregate::mint_proxied_entries(&config, &validated, Some(&meta));
                aggregated.excluded_count += minted.excluded_count;
                aggregated.excluded_uris.extend(minted.excluded_uris);
                completed.insert(config.name.clone(), minted.entries);
            }
            Err(error) => {
                aggregated.unreachable_upstreams += 1;
                tracing::warn!(
                    upstream = %config.name,
                    error = %error,
                    "skipping an upstream while searching skills"
                );
            }
        }
        // Publish bounded, deterministic progress before waiting on siblings.
        // The caller owns this snapshot and may retain it when cancelling us.
        aggregated.entries = completed.values().flatten().take(limit).cloned().collect();
        on_progress(&aggregated);
    }
    aggregated
}

#[cfg(feature = "gateway")]
fn provider_error_to_tool(error: SkillProviderError) -> ToolError {
    provider_error_with_failure_kind(error, "upstream_error")
}

#[cfg(feature = "gateway")]
async fn origin_meta(
    origin: &str,
    pool: &UpstreamPool,
    access: ToolAccess,
) -> serde_json::Map<String, serde_json::Value> {
    let reachable = if access == ToolAccess::Direct {
        pool.healthy_tool_names_for_upstream(origin).await
    } else {
        Vec::new()
    };
    aggregate::origin_meta(origin, access, &reachable)
}

#[cfg(feature = "gateway")]
fn min_ttl(current: Option<u64>, incoming: Option<u64>) -> Option<u64> {
    match (current, incoming) {
        (Some(left), Some(right)) => Some(left.min(right)),
        (left, right) => left.or(right),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::skills::local::LocalSkill;
    use crate::skills::providers::{ArtifactSkillAccess, FirstPartySkillProviders};
    use labby_runtime::artifacts::LibraryOwnership;
    use labby_runtime::skills::wire::SkillResource;

    #[test]
    fn invalid_cursor_keeps_the_list_error_kind_and_message() {
        for message in [
            "skills/list cursor is invalid or stale",
            "skills/list cursor is outside the current catalog",
        ] {
            let error = invalid_cursor(message);
            assert_eq!(error.kind(), "invalid_cursor");
            assert_eq!(error.user_message(), message);
        }
    }

    #[test]
    fn emitted_provider_errors_have_registered_origins() {
        use SkillProviderError as E;
        use labby_runtime::agent_error::{AgentErrorOrigin, origin_for_kind};
        for (error, origin) in [
            (
                E::InvalidRequest {
                    field: "uri",
                    reason: "invalid",
                },
                AgentErrorOrigin::Validation,
            ),
            (E::WrongProvider, AgentErrorOrigin::Validation),
            (E::SkillNotFound, AgentErrorOrigin::Discovery),
            (E::ResourceNotFound, AgentErrorOrigin::Discovery),
            (E::ManifestStale, AgentErrorOrigin::Validation),
            (
                E::Integrity { reason: "digest" },
                AgentErrorOrigin::Validation,
            ),
            (
                E::LimitExceeded {
                    what: "bytes",
                    limit: 1,
                },
                AgentErrorOrigin::Budget,
            ),
            (E::DeadlineExceeded, AgentErrorOrigin::UpstreamTransport),
            (
                E::RateLimited {
                    message: "alpha is rate limiting this gateway; retry after 40 s".into(),
                },
                AgentErrorOrigin::Budget,
            ),
            (
                E::Unavailable {
                    reason: "offline".into(),
                },
                AgentErrorOrigin::UpstreamTransport,
            ),
            (
                E::Provider {
                    reason: "failed".into(),
                },
                AgentErrorOrigin::UpstreamTransport,
            ),
        ] {
            let local = first_party_provider_error_to_tool(error.clone());
            assert_eq!(origin_for_kind(local.kind()), origin);
            #[cfg(feature = "gateway")]
            assert_eq!(
                origin_for_kind(provider_error_to_tool(error).kind()),
                origin
            );
        }
    }

    #[tokio::test]
    async fn native_pages_reuse_immutable_catalog_without_rebuilding() {
        use crate::skills::registry::{FirstPartyGenerationManager, GenerationLimits};
        #[cfg(target_os = "macos")]
        let root = tempfile::tempdir_in("/private/tmp").unwrap();
        #[cfg(not(target_os = "macos"))]
        let root = tempfile::tempdir().unwrap();
        for index in 0..385 {
            let dir = root.path().join(format!("page-{index:03}"));
            std::fs::create_dir(&dir).unwrap();
            std::fs::write(
                dir.join("SKILL.md"),
                format!("---\nname: page-{index:03}\ndescription: pagination\n---\n\n# Body\n"),
            )
            .unwrap();
        }
        let manager = FirstPartyGenerationManager::new(
            root.path().to_path_buf(),
            GenerationLimits {
                active_skills: 512,
                ..GenerationLimits::default()
            },
        );
        let generation = manager.generation();
        assert!(
            generation.providers.discover().len() >= 385,
            "fixture Skill admission failed: {:?}",
            generation.rejected
        );
        let context = SkillRegistryContext::from_generation(generation);
        let first = native_catalog_snapshot(&context).await.unwrap();
        let mut cursor = None;
        let mut count = 0;
        let mut pages = 0;
        loop {
            // Native MCP requests reconstruct their context on every page.
            let generation = manager.generation();
            assert!(
                generation.providers.discover().len() >= 385,
                "fixture Skill admission failed: {:?}",
                generation.rejected
            );
            let context = SkillRegistryContext::from_generation(generation);
            let snapshot = native_catalog_snapshot(&context).await.unwrap();
            assert!(
                Arc::ptr_eq(&first, &snapshot),
                "unchanged native traversal must reuse its assembled catalog"
            );
            let page = list_visible_skills_page(&context, cursor.as_deref())
                .await
                .unwrap();
            count += page.skills.len();
            pages += 1;
            cursor = page.next_cursor;
            if cursor.is_none() {
                break;
            }
        }
        assert_eq!(pages, 4);
        assert!(count >= 385);
    }

    #[test]
    fn native_pages_from_oversized_catalog_only_inflate_the_requested_page() {
        let context = artifact_context(SkillVisibility::Private)
            .with_artifact_access(artifact_access("tenant-a", "owner", false));
        for origins in [10, 100] {
            let mut listing = first_party_skill_listing(&context);
            let base = listing.skills.first().unwrap().clone();
            listing.skills = (0..origins * 256)
                .map(|i| {
                    let mut entry = base.clone();
                    entry.uri = format!("skill://origin-{}/skill-{i}/SKILL.md", i / 256);
                    entry
                        .frontmatter
                        .insert("description".into(), "x".repeat(4000).into());
                    entry
                })
                .collect();
            let (snapshot, bytes) =
                NativeCatalogSnapshot::new(listing, "oversized".into(), std::time::Instant::now())
                    .unwrap();
            assert!(bytes < NATIVE_CATALOG_CACHE_BYTES);
            assert_eq!(snapshot.listing.skills.len(), 0);
            for cursor in [
                "not-issued-by-labby".to_owned(),
                encode_list_cursor(&context, "replaced", NATIVE_SKILLS_LIST_PAGE_SIZE),
                encode_list_cursor(&context, "oversized", 1),
                encode_list_cursor(&context, "oversized", origins * 256),
            ] {
                assert_eq!(
                    snapshot.page(&context, Some(&cursor)).unwrap_err().kind(),
                    "invalid_cursor",
                    "{cursor}"
                );
            }
            let started = std::time::Instant::now();
            let mut cursor = None;
            let mut count = 0;
            loop {
                let page = snapshot.page(&context, cursor.as_deref()).unwrap();
                assert_eq!(
                    page.skills[0].uri,
                    format!("skill://origin-{}/skill-{count}/SKILL.md", count / 256)
                );
                count += page.skills.len();
                cursor = page.next_cursor;
                if cursor.is_none() {
                    break;
                }
            }
            assert_eq!(count, origins * 256);
            eprintln!(
                "{origins} origins, {count} rows, {bytes} retained bytes, traversal {:?}",
                started.elapsed()
            );
        }
    }

    #[cfg(feature = "gateway")]
    #[test]
    fn direct_page_serializes_reachable_tools_once_for_an_origin() {
        let context = artifact_context(SkillVisibility::Private)
            .with_artifact_access(artifact_access("tenant-a", "owner", false));
        let mut listing = first_party_skill_listing(&context);
        let mut entry = listing.skills[0].clone();
        entry.uri = "skill://origin/skill/SKILL.md".into();
        let tools = (0..100)
            .map(|i| format!("origin-tool-{i:03}"))
            .collect::<Vec<_>>();
        let mut meta = aggregate::origin_meta("origin", ToolAccess::Direct, &tools);
        entry.meta = Some(meta.clone());
        listing.skills = vec![entry.clone(); 256];
        let before = serde_json::to_string(&listing).unwrap();
        let mut proxied = ProxiedSkills::default();
        proxied.take_origin_tools("origin", &mut meta);
        entry.meta = Some(meta);
        listing.skills.fill(entry);
        listing.meta = Some(serde_json::Map::from_iter([(
            aggregate::SKILL_ORIGINS_META_KEY.into(),
            proxied.origins.into(),
        )]));
        let after = serde_json::to_string(&listing).unwrap();
        assert_eq!(before.matches("origin-tool-099").count(), 256);
        assert_eq!(after.matches("origin-tool-099").count(), 1);
        let page = paginate_visible_skills(&context, listing, None).unwrap();
        assert_eq!(
            page.meta.unwrap()[aggregate::SKILL_ORIGINS_META_KEY]["origin"]
                .as_array()
                .unwrap()
                .len(),
            100
        );
        eprintln!(
            "256 skills, 100 tools: {} bytes before and {} after",
            before.len(),
            after.len()
        );
    }

    #[tokio::test]
    async fn native_page_cache_retains_more_than_32_small_caller_catalogs() {
        let base = artifact_context(SkillVisibility::Private);
        let owner = base
            .clone()
            .with_artifact_access(artifact_access("tenant-a", "owner", false));
        let before = native_catalog_snapshot(&owner).await.unwrap();
        for index in 0..40 {
            let caller = base.clone().with_artifact_access(artifact_access(
                "tenant-a",
                &format!("other-{index}"),
                false,
            ));
            let private = native_catalog_snapshot(&caller).await.unwrap();
            assert!(
                private
                    .listing
                    .skills
                    .iter()
                    .all(|skill| skill.uri != "skill://labby/artifact/SKILL.md")
            );
        }
        assert!(Arc::ptr_eq(
            &before,
            &native_catalog_snapshot(&owner).await.unwrap()
        ));
    }

    #[tokio::test]
    async fn native_page_cache_keeps_artifact_callers_isolated() {
        let base = artifact_context(SkillVisibility::Private);
        let owner = base
            .clone()
            .with_artifact_access(artifact_access("tenant-a", "owner", false));
        let stranger = base.with_artifact_access(artifact_access("tenant-a", "stranger", false));
        let owner_page = list_visible_skills_page(&owner, None).await.unwrap();
        assert!(
            owner_page
                .skills
                .iter()
                .any(|entry| entry.uri == "skill://labby/artifact/SKILL.md")
        );
        let stranger_page = list_visible_skills_page(&stranger, None).await.unwrap();
        assert!(
            !stranger_page
                .skills
                .iter()
                .any(|entry| entry.uri == "skill://labby/artifact/SKILL.md")
        );
    }

    #[tokio::test]
    #[cfg(all(feature = "gateway", feature = "proxy-testkit"))]
    async fn native_page_cache_rejects_replaced_upstream_catalog() {
        use crate::skills::registry::{FirstPartyGenerationManager, GenerationLimits};
        use labby_gateway::gateway::manager::GatewayRuntimeHandle;
        use labby_runtime::gateway_config::{GatewayConfig, UpstreamConfig};
        use serde_json::json;
        let listing = |description: &str| {
            let entries = (0..129).map(|index| {
                let uri = format!("skill://native/page-{index:03}/SKILL.md");
                json!({"uri": uri, "frontmatter": {"name": format!("page-{index:03}"), "description": description},
                    "resources": [{"uri": uri, "digest": ResourceDigest::of_bytes(b"body").to_wire(), "size": 4}]})
            }).collect::<Vec<_>>();
            json!({"resultType": "complete", "skills": entries, "ttlMs": 30000})
        };
        let pool = Arc::new(UpstreamPool::new());
        pool.insert_scripted_skills_server_for_tests(
            "up",
            listing("old"),
            json!({}),
            std::collections::HashMap::new(),
        )
        .await;
        let runtime = GatewayRuntimeHandle::default();
        runtime.swap(Some(Arc::clone(&pool))).await;
        let gateway = Arc::new(
            crate::dispatch::gateway::config_store::test_gateway_manager(
                std::path::PathBuf::from("config.toml"),
                runtime,
            ),
        );
        let config: UpstreamConfig =
            serde_json::from_value(json!({"name": "up", "command": "true", "proxy_skills": true}))
                .unwrap();
        gateway
            .seed_config_unchecked_for_tests(GatewayConfig {
                upstream: vec![config],
                ..GatewayConfig::default()
            })
            .await;
        let root = tempfile::tempdir().unwrap();
        let generation = FirstPartyGenerationManager::new(
            root.path().to_path_buf(),
            GenerationLimits::default(),
        )
        .generation();
        let context = SkillRegistryContext::from_generation_with_manager(
            Arc::clone(&generation),
            gateway,
            SkillCallerScope::root(Some("alice".to_string()), ToolAccess::Direct),
        );
        assert!(
            native_catalog_identity(&context)
                .await
                .is_some_and(|identity| identity.ttl_ms == 0),
            "cold origins have a bounded cache identity with zero downstream TTL"
        );
        let first = list_visible_skills_page(&context, None).await.unwrap();
        let cursor = first.next_cursor.unwrap();
        let warm = native_catalog_snapshot(&context).await.unwrap();
        assert!(
            list_visible_skills_page(&context, Some(&cursor))
                .await
                .is_ok()
        );
        let reused = native_catalog_snapshot(&context).await.unwrap();
        assert!(
            Arc::ptr_eq(&warm, &reused),
            "warm federated pages reuse the assembled snapshot"
        );
        pool.invalidate_upstream_skills("up").await;
        pool.insert_scripted_skills_server_for_tests(
            "up",
            listing("new"),
            json!({}),
            std::collections::HashMap::new(),
        )
        .await;
        let stale = list_visible_skills_page(&context, Some(&cursor))
            .await
            .unwrap_err();
        assert_eq!(stale.kind(), "invalid_cursor");
        assert_eq!(context.generation_id(), generation.id);
    }

    #[test]
    fn native_cursor_rejects_changed_upstream_catalog_with_same_local_generation() {
        use crate::skills::registry::{FirstPartyGenerationManager, GenerationLimits};

        let root = tempfile::tempdir().unwrap();
        let manager = FirstPartyGenerationManager::new(
            root.path().to_path_buf(),
            GenerationLimits::default(),
        );
        let context = SkillRegistryContext::from_generation(manager.generation());
        let entry = |index: usize| SkillEntry {
            uri: format!("skill://upstream/page-{index:03}/SKILL.md"),
            frontmatter: Default::default(),
            resources: Some(Vec::new()),
            meta: None,
        };
        let listing = SkillsListResult {
            skills: (0..129).map(entry).collect(),
            ..SkillsListResult::default()
        };
        let first = paginate_visible_skills(&context, listing.clone(), None).unwrap();
        let cursor = first.next_cursor.unwrap();
        assert_eq!(
            paginate_visible_skills(&context, listing.clone(), Some(&cursor))
                .unwrap()
                .skills
                .len(),
            1
        );

        let mut changed = listing;
        changed.skills.insert(0, entry(999));
        let digest = catalog_digest(&changed).unwrap();
        for cursor in [
            cursor,
            "not-issued-by-labby".to_owned(),
            encode_list_cursor(&context, &digest, changed.skills.len() + 1),
        ] {
            let error =
                paginate_visible_skills(&context, changed.clone(), Some(&cursor)).unwrap_err();
            assert_eq!(error.kind(), "invalid_cursor", "{cursor}");
        }
    }

    #[test]
    fn code_mode_skill_context_guard_is_unique_and_removes_context_on_drop() {
        let guard = register_code_mode_skill_context(SkillRegistryContext::first_party_only());
        let token = guard.token().to_string();
        let second = register_code_mode_skill_context(SkillRegistryContext::first_party_only());

        assert_ne!(
            token,
            second.token(),
            "request context tokens must be unique"
        );
        assert!(
            code_mode_skill_context(&token).is_some(),
            "registered context must be resolvable while its guard is alive"
        );

        drop(guard);

        assert!(
            code_mode_skill_context(&token).is_none(),
            "dropping the request guard must make the authorization context unusable"
        );
        assert!(
            code_mode_skill_context(second.token()).is_some(),
            "dropping one guard must not affect another request context"
        );
    }

    #[cfg(feature = "gateway")]
    #[test]
    fn unavailable_pool_marks_every_configured_upstream_incomplete() {
        let proxied = unavailable_proxied_skills(2);
        assert_eq!(proxied.unreachable_upstreams, 2);
        assert_eq!(proxied.cache_scope.as_deref(), Some(CACHE_SCOPE_PRIVATE));
        assert_eq!(proxied.entries, Vec::<SkillEntry>::new());
    }

    #[tokio::test]
    async fn resolution_preserves_invalid_uri_errors() {
        let context = SkillRegistryContext::first_party_only();
        let invalid = resolve_visible_skill(&context, "not a skill uri")
            .await
            .expect_err("malformed identifiers are not reported as absence");
        assert!(matches!(invalid, ToolError::InvalidParam { .. }));
        assert_eq!(
            invalid.user_message(),
            "invalid skill URI `not a skill uri`: expected a `<scheme>://` prefix"
        );
    }

    #[cfg(feature = "gateway")]
    #[tokio::test]
    async fn reading_an_invalid_uri_reports_one_readable_sentence() {
        let context = SkillRegistryContext::first_party_only();
        let Err(invalid) = read_visible_skill_file(&context, "other://labby/x/SKILL.md").await
        else {
            panic!("a URI of another scheme names no visible skill file");
        };
        assert!(matches!(invalid, ToolError::InvalidParam { .. }));
        assert_eq!(
            invalid.user_message(),
            "invalid skill URI `other://labby/x/SKILL.md`: expected the `skill://` scheme"
        );
    }

    #[cfg(feature = "gateway")]
    #[tokio::test]
    async fn resolution_preserves_missing_runtime_errors() {
        let mut root_context = SkillRegistryContext::first_party_only();
        root_context.scope = SkillCallerScope::root(None, ToolAccess::Direct);
        let unavailable = resolve_visible_skill(&root_context, "skill://remote/demo/SKILL.md")
            .await
            .expect_err("a missing gateway runtime is not reported as absence");
        assert_eq!(unavailable.kind(), "runtime_unavailable");
    }

    fn artifact_context(visibility: SkillVisibility) -> SkillRegistryContext {
        use std::collections::BTreeMap;

        use crate::skills::registry::FirstPartyGeneration;
        use labby_runtime::artifacts::LibraryOwnership;
        use labby_runtime::skills::ResourceDigest;
        use labby_runtime::skills::wire::SkillEntry;

        let manifest = "skill://labby/artifact/SKILL.md";
        let support = "skill://labby/artifact/notes.md";
        let body = "---\nname: artifact\ndescription: private\n---\n\nbody\n";
        let notes = "owner notes";
        let skill = LocalSkill {
            entry: SkillEntry {
                uri: manifest.to_owned(),
                frontmatter: labby_runtime::skills::parse_skill_md_frontmatter(body).unwrap(),
                resources: Some(vec![
                    SkillResource {
                        uri: manifest.to_owned(),
                        digest: ResourceDigest::of_bytes(body.as_bytes()).to_wire(),
                        size: body.len() as u64,
                    },
                    SkillResource {
                        uri: support.to_owned(),
                        digest: ResourceDigest::of_bytes(notes.as_bytes()).to_wire(),
                        size: notes.len() as u64,
                    },
                ]),
                meta: None,
            },
            files: Arc::new(BTreeMap::from([
                (manifest.to_owned(), body.to_owned()),
                (support.to_owned(), notes.to_owned()),
            ])),
        };
        let providers = FirstPartySkillProviders::from_artifact_skills([(
            skill,
            ArtifactSkillAccess {
                ownership: LibraryOwnership::canonical(
                    LibraryTenantId::from_canonical_projection("tenant-a").unwrap(),
                    LibraryActorId::from_canonical_projection("owner").unwrap(),
                ),
                visibility,
            },
        )]);
        SkillRegistryContext::from_generation(Arc::new(FirstPartyGeneration {
            id: 7,
            digest: "digest".to_owned(),
            active_digest: "active".to_owned(),
            providers,
            rejected: Vec::new(),
            local_epoch: 0,
            artifact_rejected: Vec::new(),
            bytes: body.len() + notes.len(),
            resources: 2,
            degraded: None,
        }))
    }

    fn artifact_access_with_platform_role(
        tenant: &str,
        actor: &str,
        is_admin: bool,
        is_platform_admin: bool,
    ) -> ArtifactAccessSnapshot {
        ArtifactAccessSnapshot::new(
            LibraryTenantId::from_canonical_projection(tenant).unwrap(),
            LibraryActorId::from_canonical_projection(actor).unwrap(),
            LibraryActorId::from_canonical_projection("project").unwrap(),
            BTreeSet::new(),
            is_admin,
            is_platform_admin,
        )
    }

    fn artifact_access(tenant: &str, actor: &str, is_admin: bool) -> ArtifactAccessSnapshot {
        artifact_access_with_platform_role(tenant, actor, is_admin, false)
    }

    use labby_runtime::skills::ResourceDigest;

    #[tokio::test]
    async fn skill_resource_cursor_rejects_changed_authorization_view() {
        let context = artifact_context(SkillVisibility::Private)
            .with_artifact_access(artifact_access("tenant-a", "owner", false));
        let key = context.catalog_visibility_key();
        let runtime = crate::mcp::runtime::McpRouteRuntime::default();
        runtime
            .store_resource_snapshot(
                key.clone(),
                "rev".to_owned(),
                Arc::from(vec![rmcp::model::Resource::new(
                    "skill://private/demo/SKILL.md",
                    "demo",
                )]),
                Default::default(),
                None,
            )
            .await;
        assert!(runtime.resource_snapshot(&key, "rev").await.is_some());
        let mut variants = Vec::new();
        let mut project = context.clone();
        project.artifact_access.as_mut().unwrap().project_id =
            LibraryActorId::from_canonical_projection("other-project").unwrap();
        variants.push(project);
        let mut teams = context.clone();
        teams
            .artifact_access
            .as_mut()
            .unwrap()
            .team_ids
            .insert(LibraryActorId::from_canonical_projection("other-team").unwrap());
        variants.push(teams);
        let mut actor = context.clone();
        actor.artifact_access.as_mut().unwrap().actor_id =
            LibraryActorId::from_canonical_projection("other-actor").unwrap();
        variants.push(actor);
        let mut scope = context.clone();
        scope.scope = SkillCallerScope::root(Some("subject".to_owned()), ToolAccess::Direct);
        variants.push(scope);
        let mut withdrawn = context.clone();
        withdrawn.first_party = SkillRegistryContext::first_party_only().first_party;
        assert!(
            first_party_skill_listing(&withdrawn)
                .skills
                .iter()
                .all(|skill| skill.uri != "skill://labby/artifact/SKILL.md")
        );
        variants.push(withdrawn);
        for variant in variants {
            assert_ne!(variant.catalog_visibility_key(), key);
            assert!(
                runtime
                    .resource_snapshot(&variant.catalog_visibility_key(), "rev")
                    .await
                    .is_none()
            );
        }
    }

    #[test]
    fn discovery_scope_intersects_without_broadening_request_authority() {
        let mut context = SkillRegistryContext::first_party_only();
        context.scope = SkillCallerScope::restricted(
            ["allowed".to_string(), "other".to_string()],
            Some("alice".to_string()),
            ToolAccess::CodeModeOnly,
        );
        let allowed = BTreeSet::from(["allowed".to_string(), "forbidden".to_string()]);
        let narrowed = context.narrowed_to_upstreams(Some(&allowed));
        assert!(narrowed.scope.allows_upstream("allowed"));
        assert!(!narrowed.scope.allows_upstream("other"));
        assert!(!narrowed.scope.allows_upstream("forbidden"));
        assert_eq!(narrowed.scope.subject(), Some("alice"));
        assert_eq!(narrowed.scope.tool_access(), ToolAccess::CodeModeOnly);
        assert!(Arc::ptr_eq(&context.first_party, &narrowed.first_party));
        assert!(
            context.scope.allows_upstream("other"),
            "original context is unchanged"
        );
        assert_eq!(context.narrowed_to_upstreams(None).scope, context.scope);
        assert!(
            !context
                .narrowed_to_upstreams(Some(&BTreeSet::new()))
                .scope
                .allows_upstream("allowed")
        );
    }

    #[test]
    fn discovery_scope_narrows_root_and_never_expands_first_party_only() {
        let mut context = SkillRegistryContext::first_party_only();
        let allowed = BTreeSet::from(["macpoo".to_string()]);
        assert!(
            !context
                .narrowed_to_upstreams(Some(&allowed))
                .scope
                .allows_upstream("macpoo")
        );
        context.scope = SkillCallerScope::root(Some("alice".to_string()), ToolAccess::Direct);
        let narrowed = context.narrowed_to_upstreams(Some(&allowed));
        assert!(narrowed.scope.allows_upstream("macpoo"));
        assert!(!narrowed.scope.allows_upstream("depot"));
        assert_eq!(narrowed.scope.subject(), Some("alice"));
    }

    #[tokio::test]
    async fn discovery_scope_preserves_private_artifact_authorization() {
        let private = artifact_context(SkillVisibility::Private);
        let allowed = BTreeSet::from(["macpoo".to_string()]);
        let denied = private.narrowed_to_upstreams(Some(&allowed));
        assert!(
            get_visible_skill(&denied, "skill://labby/artifact/SKILL.md")
                .await
                .unwrap()
                .is_none()
        );
        let owner = private.with_artifact_access(artifact_access("tenant-a", "owner", false));
        let narrowed = owner.narrowed_to_upstreams(Some(&allowed));
        assert!(
            get_visible_skill(&narrowed, "skill://labby/artifact/SKILL.md")
                .await
                .unwrap()
                .is_some()
        );
        assert_eq!(
            read_visible_skill_file(&narrowed, "skill://labby/artifact/notes.md")
                .await
                .unwrap()
                .text(),
            Some("owner notes")
        );
    }

    #[test]
    fn default_scope_is_first_party_only() {
        let scope = SkillCallerScope::default();
        assert!(!scope.allows_upstream("github"));
        assert!(scope.subject().is_none());
    }

    #[test]
    fn root_scope_allows_every_upstream() {
        let scope = SkillCallerScope::root(Some("alice".to_string()), ToolAccess::Direct);
        assert!(scope.allows_upstream("github"));
        assert!(scope.allows_upstream("gitlab"));
        assert_eq!(scope.subject(), Some("alice"));
    }

    #[test]
    fn protected_scope_is_an_allowlist() {
        let scope = SkillCallerScope::restricted(
            ["github".to_string(), "docs".to_string()],
            None,
            ToolAccess::CodeModeOnly,
        );
        assert!(scope.allows_upstream("github"));
        assert!(scope.allows_upstream("docs"));
        assert!(!scope.allows_upstream("private"));
        assert_eq!(scope.tool_access(), ToolAccess::CodeModeOnly);
    }

    #[tokio::test]
    async fn first_party_context_lists_and_reads_same_registry() {
        let context = SkillRegistryContext::first_party_only();
        let listing = list_visible_skills(&context).await;
        let entry = listing
            .skills
            .iter()
            .find(|entry| entry.uri == "skill://labby/using-labby/SKILL.md")
            .expect("bundled skill");
        let file = read_visible_skill_file(&context, &entry.uri)
            .await
            .expect("read");
        assert_eq!(file.skill_uri, entry.uri);
        assert!(file.text().unwrap().contains("name: using-labby"));
        let digest = entry
            .resources
            .as_ref()
            .and_then(|resources| resources.iter().find(|resource| resource.uri == entry.uri))
            .expect("SKILL.md digest");
        assert_eq!(file.digest, digest.digest);
        assert_eq!(listing.ttl_ms, Some(FIRST_PARTY_SKILLS_LIST_TTL_MS));
    }

    #[tokio::test]
    async fn artifact_visibility_filters_manifest_and_unlisted_support_uri() {
        let private = artifact_context(SkillVisibility::Private);
        assert!(
            get_visible_skill(&private, "skill://labby/using-labby/SKILL.md")
                .await
                .unwrap()
                .is_some()
        );
        assert!(
            get_visible_skill(&private, "skill://labby/artifact/SKILL.md")
                .await
                .unwrap()
                .is_none()
        );
        assert!(
            get_visible_skill(&private, "skill://labby/artifact/notes.md")
                .await
                .unwrap()
                .is_none()
        );
        assert!(
            read_visible_skill_file(&private, "skill://labby/artifact/notes.md")
                .await
                .is_err()
        );

        let member = artifact_context(SkillVisibility::Private)
            .with_artifact_access(artifact_access("tenant-a", "member", false));
        assert!(
            get_visible_skill(&member, "skill://labby/artifact/SKILL.md")
                .await
                .unwrap()
                .is_none()
        );

        let owner = artifact_context(SkillVisibility::Private)
            .with_artifact_access(artifact_access("tenant-a", "owner", false));
        assert_eq!(
            read_visible_skill_file(&owner, "skill://labby/artifact/notes.md")
                .await
                .unwrap()
                .text(),
            Some("owner notes")
        );
        assert_eq!(
            list_visible_skills(&owner).await.cache_scope.as_deref(),
            Some(CACHE_SCOPE_PRIVATE)
        );

        let admin = artifact_context(SkillVisibility::Private)
            .with_artifact_access(artifact_access("tenant-a", "admin", true));
        assert!(
            resolve_visible_skill(&admin, "skill://labby/artifact/notes.md")
                .await
                .unwrap()
                .is_none(),
            "project administration does not grant access to another principal's private records"
        );

        let platform_admin = artifact_context(SkillVisibility::Private).with_artifact_access(
            artifact_access_with_platform_role("tenant-a", "platform-admin", true, true),
        );
        assert!(
            resolve_visible_skill(&platform_admin, "skill://labby/artifact/notes.md")
                .await
                .unwrap()
                .is_some()
        );

        let tenant_member = artifact_context(SkillVisibility::Tenant)
            .with_artifact_access(artifact_access("tenant-a", "member", false));
        assert!(
            resolve_visible_skill(&tenant_member, "skill://labby/artifact/notes.md")
                .await
                .unwrap()
                .is_some()
        );

        let cross_tenant = artifact_context(SkillVisibility::Tenant)
            .with_artifact_access(artifact_access("tenant-b", "owner", true));
        assert!(
            get_visible_skill(&cross_tenant, "skill://labby/artifact/notes.md")
                .await
                .unwrap()
                .is_none()
        );
    }

    #[tokio::test]
    async fn overlapping_artifact_resource_requires_access_to_every_owner() {
        use std::collections::BTreeMap;

        let shared_uri = "skill://labby/parent/child/shared.txt";
        let shared = "shared bytes";
        let make_skill = |name: &str, manifest: &str| {
            let body = format!("---\nname: {name}\ndescription: nested\n---\n");
            LocalSkill {
                entry: SkillEntry {
                    uri: manifest.to_owned(),
                    frontmatter: labby_runtime::skills::parse_skill_md_frontmatter(&body).unwrap(),
                    resources: Some(vec![
                        SkillResource {
                            uri: manifest.to_owned(),
                            digest: ResourceDigest::of_bytes(body.as_bytes()).to_wire(),
                            size: body.len() as u64,
                        },
                        SkillResource {
                            uri: shared_uri.to_owned(),
                            digest: ResourceDigest::of_bytes(shared.as_bytes()).to_wire(),
                            size: shared.len() as u64,
                        },
                    ]),
                    meta: None,
                },
                files: Arc::new(BTreeMap::from([
                    (manifest.to_owned(), body),
                    (shared_uri.to_owned(), shared.to_owned()),
                ])),
            }
        };
        let ownership = |actor: &str| {
            LibraryOwnership::canonical(
                LibraryTenantId::from_canonical_projection("tenant-a").unwrap(),
                LibraryActorId::from_canonical_projection(actor).unwrap(),
            )
        };
        let providers = FirstPartySkillProviders::from_artifact_skills([
            (
                make_skill("parent", "skill://labby/parent/SKILL.md"),
                ArtifactSkillAccess {
                    ownership: ownership("owner"),
                    visibility: SkillVisibility::Private,
                },
            ),
            (
                make_skill("child", "skill://labby/parent/child/SKILL.md"),
                ArtifactSkillAccess {
                    ownership: ownership("child-owner"),
                    visibility: SkillVisibility::Tenant,
                },
            ),
        ]);
        assert_eq!(providers.find_all(shared_uri).len(), 2);
        assert_eq!(providers.artifact_access(shared_uri).unwrap().len(), 2);
        let generation = Arc::new(FirstPartyGeneration {
            id: 8,
            digest: "nested".into(),
            active_digest: "nested-active".into(),
            providers,
            rejected: Vec::new(),
            local_epoch: 0,
            artifact_rejected: Vec::new(),
            bytes: shared.len(),
            resources: 3,
            degraded: None,
        });
        let member = SkillRegistryContext::from_generation(Arc::clone(&generation))
            .with_artifact_access(artifact_access("tenant-a", "member", false));
        let member_listing = list_visible_skills(&member).await;
        assert!(
            member_listing
                .skills
                .iter()
                .all(|entry| entry.uri != "skill://labby/parent/child/SKILL.md"),
            "a caller must not discover a skill whose complete resource set is unreadable"
        );
        assert!(read_visible_skill_file(&member, shared_uri).await.is_err());
        let owner = SkillRegistryContext::from_generation(generation)
            .with_artifact_access(artifact_access("tenant-a", "owner", false));
        assert_eq!(
            read_visible_skill_file(&owner, shared_uri)
                .await
                .unwrap()
                .text(),
            Some(shared)
        );
    }

    #[tokio::test]
    async fn supporting_file_and_manifest_remain_on_the_captured_generation() {
        use crate::skills::registry::{FirstPartyGenerationManager, GenerationLimits};

        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path().join("pinned");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("SKILL.md"),
            "---\nname: pinned\ndescription: old\n---\n\nold\n",
        )
        .unwrap();
        std::fs::write(dir.join("notes.md"), "old notes").unwrap();
        let manager = FirstPartyGenerationManager::new(
            temp.path().to_path_buf(),
            GenerationLimits::default(),
        );
        let pinned = SkillRegistryContext::from_generation(manager.generation());
        std::fs::write(
            dir.join("SKILL.md"),
            "---\nname: pinned\ndescription: new\n---\n\nnew\n",
        )
        .unwrap();
        std::fs::write(dir.join("notes.md"), "new notes").unwrap();
        manager.refresh(None).unwrap();

        let notes_uri = "skill://labby/pinned/notes.md";
        let old_entry = resolve_visible_skill(&pinned, notes_uri)
            .await
            .unwrap()
            .unwrap();
        let old_file = read_visible_skill_file(&pinned, notes_uri).await.unwrap();
        assert_eq!(old_entry.frontmatter["description"], "old");
        assert_eq!(old_file.text(), Some("old notes"));
        let resource = old_entry
            .resources
            .as_ref()
            .unwrap()
            .iter()
            .find(|resource| resource.uri == notes_uri)
            .unwrap();
        assert_eq!(resource.digest, old_file.digest);
        assert!(
            labby_runtime::skills::parse_digest(&resource.digest)
                .unwrap()
                .matches(old_file.text().unwrap().as_bytes())
        );
    }

    #[tokio::test]
    #[cfg(all(feature = "gateway", feature = "skills", feature = "proxy-testkit"))]
    async fn reminted_unlisted_supporting_uri_resolves_and_reads_through_gateway() {
        use std::collections::HashMap;

        use labby_gateway::gateway::manager::GatewayRuntimeHandle;
        use labby_runtime::gateway_config::{GatewayConfig, UpstreamConfig};
        use serde_json::json;

        let skill_body = "---\nname: unlisted\ndescription: a test skill\n---\n\n# Body\n";
        let native_skill_uri = "skill://native/unlisted/SKILL.md";
        let native_notes_uri = "skill://native/unlisted/notes.md";
        let reminted_skill_uri = "skill://up/skill/native/unlisted/SKILL.md";
        let reminted_notes_uri = "skill://up/skill/native/unlisted/notes.md";
        let notes_digest = ResourceDigest::of_bytes(b"supporting notes").to_wire();
        let parent_body = "---\nname: parent\ndescription: parent skill\n---\n";
        let child_body = "---\nname: child\ndescription: child skill\n---\n";
        let parent_uri = "skill://native/parent/SKILL.md";
        let child_uri = "skill://native/parent/child/SKILL.md";
        let shared_uri = "skill://native/parent/child/shared.txt";
        let shared_body = "shared supporting bytes";
        let shared_resource = json!({
            "uri": shared_uri,
            "digest": ResourceDigest::of_bytes(shared_body.as_bytes()).to_wire(),
            "size": shared_body.len()
        });
        let nested_listing = json!({
            "resultType": "complete",
            "skills": [
                {
                    "uri": parent_uri,
                    "frontmatter": { "name": "parent", "description": "parent skill" },
                    "resources": [
                        { "uri": parent_uri, "digest": ResourceDigest::of_bytes(parent_body.as_bytes()).to_wire(), "size": parent_body.len() },
                        { "uri":"skill://native/parent/unique.txt", "digest":ResourceDigest::of_bytes(b"unique").to_wire(),"size":6 },
                        shared_resource.clone()
                    ]
                },
                {
                    "uri": child_uri,
                    "frontmatter": { "name": "child", "description": "child skill" },
                    "resources": [
                        { "uri": child_uri, "digest": ResourceDigest::of_bytes(child_body.as_bytes()).to_wire(), "size": child_body.len() },
                        shared_resource
                    ]
                }
            ]
        });
        let unlisted_entry = json!({
            "uri": native_skill_uri,
            "frontmatter": { "name": "unlisted", "description": "a test skill" },
            "resources": [
                {
                    "uri": native_skill_uri,
                    "digest": ResourceDigest::of_bytes(skill_body.as_bytes()).to_wire(),
                    "size": skill_body.len()
                },
                { "uri": native_notes_uri, "digest": notes_digest, "size": "supporting notes".len() }
            ]
        });

        let pool = Arc::new(UpstreamPool::new());
        pool.insert_scripted_skills_server_for_tests(
            "up",
            nested_listing,
            unlisted_entry,
            HashMap::from([
                (native_skill_uri.to_string(), skill_body.to_string()),
                (native_notes_uri.to_string(), "supporting notes".to_string()),
                (parent_uri.to_string(), parent_body.to_string()),
                (child_uri.to_string(), child_body.to_string()),
                (shared_uri.to_string(), shared_body.to_string()),
            ]),
        )
        .await;

        let upstream = UpstreamConfig {
            secret_env: Default::default(),
            display_name: None,
            lifecycle: None,
            enabled: true,
            name: "up".to_string(),
            url: None,
            transport: None,
            socket_path: None,
            headers: Default::default(),
            headers_env: Default::default(),
            agent_host_url: None,
            bearer_token_env: None,
            command: Some("true".to_string()),
            args: Vec::new(),
            env: Default::default(),
            proxy_resources: false,
            proxy_prompts: false,
            expose_tools: None,
            expose_resources: None,
            expose_prompts: None,
            proxy_skills: true,
            proxy_apps: false,
            share_with_members: false,
            expose_skills: None,
            code_mode_hint: None,
            oauth: None,
            imported_from: None,
            priority: 1.0,
        };
        let runtime = GatewayRuntimeHandle::default();
        runtime.swap(Some(pool)).await;
        let gateway_manager = Arc::new(
            crate::dispatch::gateway::config_store::test_gateway_manager(
                std::path::PathBuf::from("config.toml"),
                runtime,
            ),
        );
        gateway_manager
            .seed_config_unchecked_for_tests(GatewayConfig {
                upstream: vec![upstream],
                ..GatewayConfig::default()
            })
            .await;
        let generation_root = tempfile::tempdir().unwrap();
        let generation_skill = generation_root.path().join("generation-marker");
        std::fs::create_dir_all(&generation_skill).unwrap();
        std::fs::write(
            generation_skill.join("SKILL.md"),
            "---\nname: generation-marker\ndescription: old\n---\n",
        )
        .unwrap();
        let generation_manager = crate::skills::registry::FirstPartyGenerationManager::new(
            generation_root.path().to_path_buf(),
            crate::skills::registry::GenerationLimits::default(),
        );
        let pinned_generation = generation_manager.generation();
        let pinned_id = pinned_generation.id;
        let context = SkillRegistryContext::from_generation_with_manager(
            pinned_generation,
            gateway_manager,
            SkillCallerScope::root(Some("alice".to_string()), ToolAccess::Direct),
        );
        std::fs::write(
            generation_skill.join("SKILL.md"),
            "---\nname: generation-marker\ndescription: new\n---\n",
        )
        .unwrap();
        generation_manager.refresh(None).unwrap();
        assert_ne!(pinned_id, generation_manager.generation().id);
        assert_eq!(context.generation_id(), pinned_id);

        let listing = list_visible_skills(&context).await;
        assert!(
            listing
                .skills
                .iter()
                .any(|entry| entry.uri.ends_with("/parent/SKILL.md"))
        );
        assert!(
            listing
                .skills
                .iter()
                .any(|entry| entry.uri.ends_with("/parent/child/SKILL.md"))
        );
        let listed_owner =
            resolve_visible_skill(&context, "skill://up/skill/native/parent/unique.txt")
                .await
                .unwrap()
                .expect("listed supporting file owner");
        assert!(listed_owner.uri.ends_with("/parent/SKILL.md"));
        let reminted_shared_uri = "skill://up/skill/native/parent/child/shared.txt";
        let shared_file = read_visible_skill_file(&context, reminted_shared_uri)
            .await
            .expect("identically bound nested supporting resource remains readable");
        assert_eq!(shared_file.text(), Some(shared_body));

        let fetched = get_visible_skill(&context, reminted_skill_uri)
            .await
            .unwrap()
            .expect("unlisted skill resolves through skills/get");
        assert_eq!(fetched.uri, reminted_skill_uri);

        let entry = resolve_visible_skill(&context, reminted_notes_uri)
            .await
            .unwrap()
            .expect("unlisted supporting URI resolves through cached ownership");
        assert_eq!(entry.uri, reminted_skill_uri);
        assert!(entry.resources.as_ref().is_some_and(|resources| {
            resources
                .iter()
                .any(|resource| resource.uri == reminted_notes_uri)
        }));

        let file = read_visible_skill_file(&context, reminted_notes_uri)
            .await
            .expect("cached owner binds the supporting resource read");
        assert_eq!(file.uri, reminted_notes_uri);
        assert_eq!(file.skill_uri, reminted_skill_uri);
        assert_eq!(file.origin, "up");
        assert_eq!(file.digest, notes_digest);
        assert_eq!(file.text(), Some("supporting notes"));
    }

    /// Poll the usage store until `count` rows land; writes are detached.
    #[cfg(feature = "gateway")]
    async fn usage_rows(
        store: &labby_gateway::usage::UsageStore,
        count: usize,
    ) -> Vec<labby_gateway::usage::query::UpstreamCallRecordView> {
        for _ in 0..200 {
            let (rows, _, _) = store
                .list_calls(labby_gateway::usage::query::UsageCallsQuery {
                    limit: 100,
                    ..Default::default()
                })
                .await
                .unwrap();
            if rows.len() >= count {
                return rows;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        panic!("usage store never reached {count} rows");
    }

    #[cfg(feature = "gateway")]
    #[tokio::test]
    async fn skill_reads_and_gets_are_counted_by_origin_and_name() {
        use labby_gateway::gateway::manager::GatewayRuntimeHandle;
        let directory = tempfile::tempdir().unwrap();
        let store = Arc::new(
            labby_gateway::usage::UsageStore::open(directory.path().join("usage.db"))
                .await
                .unwrap(),
        );
        let manager = Arc::new(
            crate::dispatch::gateway::config_store::test_gateway_manager(
                std::path::PathBuf::from("config.toml"),
                GatewayRuntimeHandle::default(),
            )
            .with_usage_store(Arc::clone(&store)),
        );
        let context = SkillRegistryContext::with_manager(
            manager,
            SkillCallerScope::root(None, ToolAccess::Direct),
        );
        let skill_md = "skill://labby/using-labby/SKILL.md";
        let entry = resolve_visible_skill(&context, skill_md)
            .await
            .unwrap()
            .expect("bundled skill resolves");
        read_visible_skill_file(&context, skill_md).await.unwrap();
        let supporting = entry
            .resources
            .iter()
            .flatten()
            .map(|resource| resource.uri.clone())
            .find(|uri| uri != skill_md);
        if let Some(uri) = &supporting {
            read_visible_skill_file(&context, uri).await.unwrap();
        }
        assert!(
            read_visible_skill_file(&context, "skill://labby/no-such-skill/SKILL.md")
                .await
                .is_err()
        );
        // Invalid input is not a use, and neither is a miss on an origin that
        // does not exist: callers must not be able to mint usage rows.
        assert!(
            read_visible_skill_file(&context, "not a skill uri")
                .await
                .is_err()
        );
        drop(read_visible_skill_file(&context, "skill://no-such-origin/x/SKILL.md").await);
        // `skills/get` answers only for the skill's own URI.
        if let Some(uri) = &supporting {
            assert!(get_visible_skill(&context, uri).await.unwrap().is_none());
        }

        let expected = 3 + 2 * usize::from(supporting.is_some());
        let rows = usage_rows(&store, expected).await;
        let mut seen = rows
            .iter()
            .map(|row| {
                assert_eq!(row.capability, "skills");
                (
                    row.operation.as_str(),
                    row.upstream.as_str(),
                    row.tool.as_str(),
                    row.outcome.as_str(),
                )
            })
            .collect::<Vec<_>>();
        seen.sort_unstable();
        let mut want = vec![
            ("skill.get", "labby", "using-labby", "ok"),
            ("skill.read", "labby", "using-labby", "ok"),
            ("skill.read", "labby", "(unresolved)", "not_found"),
        ];
        if supporting.is_some() {
            want.push(("skill.file.read", "labby", "using-labby", "ok"));
            want.push(("skill.get", "labby", "(unresolved)", "not_found"));
        }
        want.sort_unstable();
        assert_eq!(rows.len(), expected, "{seen:?}");
        assert_eq!(seen.len(), want.len());
        assert_eq!(seen, want);
    }

    #[tokio::test]
    async fn first_party_only_context_records_nothing_and_never_panics() {
        // No manager means no usage store; recording must be a silent no-op.
        let context = SkillRegistryContext::first_party_only();
        record_skill_use(
            &context,
            "skill.read",
            Some("skill://labby/using-labby/SKILL.md"),
            "skill://labby/using-labby/SKILL.md",
            "ok",
            std::time::Instant::now(),
        )
        .await;
    }
}

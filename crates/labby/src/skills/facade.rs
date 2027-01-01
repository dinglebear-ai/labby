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
    let context = context.with_unlisted();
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
            None => Some(Arc::new(
                SkillRegistryContext::first_party_only().with_unlisted(),
            )),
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
    /// The only skills there are for this caller, by URI. Their servers are
    /// reachable for them alone, whatever `allowed_upstreams` was.
    only_skills: Option<BTreeSet<String>>,
    /// Servers in reach only for a listed skill, whose tools are not.
    skill_only_servers: BTreeSet<String>,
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
            only_skills: None,
            skill_only_servers: BTreeSet::new(),
            subject: None,
            tool_access: ToolAccess::Direct,
        }
    }

    #[must_use]
    pub(crate) fn root(subject: Option<String>, tool_access: ToolAccess) -> Self {
        Self {
            allowed_upstreams: None,
            only_skills: None,
            skill_only_servers: BTreeSet::new(),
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
            only_skills: None,
            skill_only_servers: BTreeSet::new(),
            subject,
            tool_access,
        }
    }

    /// Hold exactly these skills, when the route lists them.
    #[must_use]
    pub(crate) fn with_only_skills(mut self, only: Option<BTreeSet<String>>) -> Self {
        if let Some(only) = &only {
            let servers = only
                .iter()
                .filter_map(|uri| parse_skill_uri(uri).ok())
                .map(|uri| uri.origin().to_owned())
                .collect::<BTreeSet<_>>();
            self.skill_only_servers = servers
                .iter()
                .filter(|name| !self.allows_upstream(name))
                .cloned()
                .collect();
            self.allowed_upstreams = Some(servers);
        }
        self.only_skills = only;
        self
    }

    /// Whether the route leaves room for the skill with this URI.
    #[must_use]
    pub(crate) fn allows_skill(&self, uri: &str) -> bool {
        self.only_skills
            .as_ref()
            .is_none_or(|only| only.contains(uri))
    }

    #[cfg(feature = "gateway")]
    fn held(&self, mut entries: Vec<SkillEntry>) -> Vec<SkillEntry> {
        entries.retain(|entry| self.allows_skill(&entry.uri));
        entries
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
    /// Whether skills that no client lists are among the results: only in Code
    /// Mode, which is how an agent finds them.
    unlisted: bool,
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
            .filter(|entry| self.lists_first_party_entry(entry))
            .map(|entry| entry.validated().entry.uri.clone())
            .collect::<Vec<_>>();
        visible_uris.sort_unstable();
        visible_uris.dedup();
        let view = serde_json::json!({
            "visibleFirstPartyUris": visible_uris,
            "allowedUpstreams": self.scope.allowed_upstreams,
            "onlySkills": self.scope.only_skills,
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
            unlisted: false,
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
            unlisted: false,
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
            unlisted: false,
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
            unlisted: false,
        }
    }

    /// Restrict execution discovery before any federation. The intersection
    /// can only narrow request authority; generation, subject and Artifact
    /// access remain the same immutable request snapshot.
    #[cfg(any(all(feature = "gateway", feature = "skills"), test))]
    pub(crate) fn narrowed_to_upstreams(&self, allowed: Option<&BTreeSet<String>>) -> Self {
        // A route's own list of skills is already exact, and it can name a skill
        // of a server whose tools the run may not use.
        match allowed {
            Some(allowed) if self.scope.only_skills.is_none() => self.asking_only(allowed),
            _ => self.clone(),
        }
    }

    /// Ask no server but `servers` for its skills, also not for a skill that the
    /// route lists by itself.
    #[cfg(any(all(feature = "gateway", feature = "skills"), test))]
    pub(crate) fn asking_only(&self, servers: &BTreeSet<String>) -> Self {
        let mut narrowed = self.clone();
        narrowed.scope.allowed_upstreams = Some(
            servers
                .iter()
                .filter(|name| self.scope.allows_upstream(name))
                .cloned()
                .collect(),
        );
        narrowed
    }

    /// Hold exactly these skills, when the route lists them.
    #[must_use]
    pub(crate) fn with_only_skills(mut self, only: Option<BTreeSet<String>>) -> Self {
        self.scope = self.scope.with_only_skills(only);
        self
    }

    /// Whether the route lists its skills one by one.
    #[must_use]
    #[cfg(all(feature = "gateway", feature = "skills"))]
    pub(crate) fn lists_skills(&self) -> bool {
        self.scope.only_skills.is_some()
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

    /// The same view with the skills that no client lists, for Code Mode.
    fn with_unlisted(mut self) -> Self {
        self.unlisted = true;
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

    /// Whether a listing or a search shows this skill. One that it leaves out can
    /// still be read by its URI.
    fn lists_first_party_entry(&self, entry: &SkillProviderEntry) -> bool {
        let manifest = entry.descriptor().id.source_id();
        (self.unlisted || !self.first_party.providers.is_unlisted(manifest))
            && self.permits_first_party_entry(entry)
    }

    fn permits_first_party_entry(&self, entry: &SkillProviderEntry) -> bool {
        self.scope.allows_skill(&entry.validated().entry.uri)
            && self.permits_first_party_uri(entry.descriptor().id.source_id())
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
    let mut entries_filtered = 0usize;
    let mut first_party_skills = Vec::with_capacity(discovered.len());
    for entry in discovered {
        if context.lists_first_party_entry(entry) {
            first_party_skills.push(provider_entry_to_wire(entry.clone()));
        } else {
            entries_filtered += 1;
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
    tracing::debug!(entries_filtered, "filtered first-party Skills");

    listing
}

/// The Skills that the directory URI can belong to: Labby's own, or those of
/// the one connected server that the URI names. No other server is asked.
pub(crate) async fn directory_skill_listing(
    context: &SkillRegistryContext,
    uri: &str,
) -> Result<SkillsListResult, ToolError> {
    #[cfg_attr(not(feature = "gateway"), allow(unused_mut))]
    let mut listing = first_party_skill_listing(context);
    #[cfg(feature = "gateway")]
    {
        let prefix = format!("{uri}/");
        let own = listing
            .skills
            .iter()
            .flat_map(|skill| skill.resources.iter().flatten())
            .any(|file| file.uri == uri || file.uri.starts_with(&prefix));
        if !own {
            listing.skills = proxied_directory_skills(context, uri).await?;
        }
    }
    #[cfg(not(feature = "gateway"))]
    let _ = uri;
    Ok(listing)
}

#[cfg(feature = "gateway")]
async fn proxied_directory_skills(
    context: &SkillRegistryContext,
    uri: &str,
) -> Result<Vec<SkillEntry>, ToolError> {
    let origin = parse_skill_uri(uri)
        .map_err(|error| ToolError::InvalidParam {
            message: error.user_message().to_string(),
            param: "uri".to_string(),
        })?
        .origin()
        .to_string();
    if !context.scope.allows_upstream(&origin) {
        return Ok(Vec::new());
    }
    let Some(manager) = context.manager.as_deref() else {
        return Ok(Vec::new());
    };
    let Some(config) = manager
        .upstream_config(&origin)
        .await
        .filter(|config| config.enabled && config.proxy_skills)
    else {
        return Ok(Vec::new());
    };
    let pool = manager.current_pool().await.ok_or_else(|| ToolError::Sdk {
        sdk_kind: "runtime_unavailable".into(),
        message: "gateway runtime is unavailable while reading a skill directory".into(),
    })?;
    let provider = SepSkillProvider::new(
        pool,
        config.clone(),
        context.scope.subject().map(str::to_string),
    );
    let skills = provider
        .discover(&SkillDiscoverRequest::default())
        .await
        .map_err(provider_error_to_tool)?
        .skills
        .into_iter()
        .map(SkillProviderEntry::into_validated)
        .collect::<Vec<_>>();
    let minted = aggregate::mint_proxied_entries(&config, &skills, None);
    Ok(context.scope.held(minted.entries))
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
        let offset = decode_list_cursor(context, &self.digest, cursor, self.entry_count)?;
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
    full_listing(native_catalog_snapshot(context).await?).await
}

async fn full_listing(snapshot: Arc<NativeCatalogSnapshot>) -> Result<SkillsListResult, ToolError> {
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

type LoadingCatalog = tokio::sync::watch::Receiver<Option<Arc<NativeCatalogSnapshot>>>;

/// Catalogs being loaded for [`skill_listing_within`], by cache key. The key
/// holds the caller's whole scope, so only the same caller shares a load.
static LOADING_CATALOGS: LazyLock<
    std::sync::Mutex<std::collections::HashMap<String, LoadingCatalog>>,
> = LazyLock::new(Default::default);
const MAX_LOADING_CATALOGS: usize = 32;

/// Takes a load off the list when it ends, however it ends.
struct LoadingCatalogGuard(String);

impl Drop for LoadingCatalogGuard {
    fn drop(&mut self) {
        LOADING_CATALOGS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&self.0);
    }
}

/// [`cached_skill_listing`] for a person who is waiting: `None` when a server
/// takes longer than `wait`. The load goes on by itself and fills the cache, and
/// asking again meanwhile joins it instead of starting another.
pub(crate) async fn skill_listing_within(
    context: &SkillRegistryContext,
    wait: std::time::Duration,
) -> Result<Option<SkillsListResult>, ToolError> {
    let load = async {
        let Some(identity) = native_catalog_identity(context).await else {
            return cached_skill_listing(context).await.map(Some);
        };
        if let Some(snapshot) = cached_catalog(&identity.key) {
            return full_listing(snapshot).await.map(Some);
        }
        let Some(mut loading) = join_or_load(context, identity.key) else {
            return Ok(None);
        };
        // An error here means that the load failed and was logged.
        let Ok(snapshot) = loading
            .wait_for(Option::is_some)
            .await
            .map(|found| found.clone())
        else {
            return Ok(None);
        };
        match snapshot {
            Some(snapshot) => full_listing(snapshot).await.map(Some),
            None => Ok(None),
        }
    };
    tokio::time::timeout(wait, load).await.unwrap_or(Ok(None))
}

fn join_or_load(context: &SkillRegistryContext, key: String) -> Option<LoadingCatalog> {
    let mut loads = LOADING_CATALOGS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some(loading) = loads.get(&key) {
        return Some(loading.clone());
    }
    if loads.len() >= MAX_LOADING_CATALOGS {
        return None;
    }
    let (done, loading) = tokio::sync::watch::channel(None);
    loads.insert(key.clone(), loading.clone());
    let guard = LoadingCatalogGuard(key);
    let context = context.clone();
    tokio::spawn(async move {
        let _guard = guard;
        match native_catalog_snapshot(&context).await {
            Ok(snapshot) => {
                done.send_replace(Some(snapshot));
            }
            Err(error) => tracing::warn!(kind = error.kind(), "Skill catalog load failed"),
        }
    });
    Some(loading)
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
                        let origin = origin_meta(&config.name, &pool, &context.scope).await;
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

/// The catalog kept under `key`, if it is still fresh.
fn cached_catalog(key: &str) -> Option<Arc<NativeCatalogSnapshot>> {
    let mut cache = NATIVE_CATALOG_CACHE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    cache.retain(|entry| {
        entry.snapshot.created.elapsed().as_millis() < u128::from(FIRST_PARTY_SKILLS_LIST_TTL_MS)
    });
    let index = cache.iter().position(|entry| entry.key == key)?;
    let entry = cache.remove(index)?;
    let snapshot = Arc::clone(&entry.snapshot);
    cache.push_back(entry);
    Some(snapshot)
}

async fn native_catalog_snapshot(
    context: &SkillRegistryContext,
) -> Result<Arc<NativeCatalogSnapshot>, ToolError> {
    let started = std::time::Instant::now();
    let identity = native_catalog_identity(context).await;
    if let Some(identity) = &identity
        && let Some(snapshot) = cached_catalog(&identity.key)
    {
        tracing::debug!(
            cache_hit = true,
            elapsed_ms = started.elapsed().as_millis(),
            "native Skill catalog page snapshot"
        );
        return Ok(snapshot);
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
    let total = listing.skills.len();
    let offset = decode_list_cursor(context, digest, cursor, total)?;
    let end = offset
        .saturating_add(NATIVE_SKILLS_LIST_PAGE_SIZE)
        .min(listing.skills.len());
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
    cursor: Option<&str>,
    total: usize,
) -> Result<usize, ToolError> {
    let Some(cursor) = cursor else { return Ok(0) };
    let offset = cursor
        .rsplit_once(':')
        .and_then(|(_, value)| value.parse::<usize>().ok())
        .filter(|&offset| cursor == encode_list_cursor(context, digest, offset))
        .ok_or_else(|| invalid_cursor("skills/list cursor is invalid or stale"))?;
    if offset == 0 || offset >= total || !offset.is_multiple_of(NATIVE_SKILLS_LIST_PAGE_SIZE) {
        return Err(invalid_cursor(
            "skills/list cursor is outside the current catalog",
        ));
    }
    Ok(offset)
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

/// The skill at `uri`, without counting it as a use: for the prompt menu, which
/// only shows that the skill is there.
pub(crate) async fn visible_skill_entry(
    context: &SkillRegistryContext,
    uri: &str,
) -> Result<Option<SkillEntry>, ToolError> {
    Ok(resolve_visible_skill_unrecorded(context, uri)
        .await?
        .filter(|entry| entry.uri == uri))
}

async fn resolve_visible_skill_unrecorded(
    context: &SkillRegistryContext,
    uri: &str,
) -> Result<Option<SkillEntry>, ToolError> {
    let owner = resolve_skill_owner(context, uri).await?;
    Ok(owner.filter(|entry| context.scope.allows_skill(&entry.uri)))
}

async fn resolve_skill_owner(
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
            let meta = origin_meta(&origin, &pool, &context.scope).await;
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
        let meta = origin_meta(&origin, &pool, &context.scope).await;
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
    let mut first_party_owners = context.first_party.providers.find_all(uri);
    let known = !first_party_owners.is_empty();
    first_party_owners.retain(|owner| context.scope.allows_skill(&owner.validated().entry.uri));
    if known && first_party_owners.is_empty() {
        return Err(unknown_file(uri));
    }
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

        owners.retain(|owner| context.scope.allows_skill(&owner.uri));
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

    // A cap must not be spent on skills that the route's list leaves out.
    let provider_max_items = provider_max_items.filter(|_| context.scope.only_skills.is_none());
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
                let mut meta = origin_meta(&config.name, &pool, &context.scope).await;
                aggregated.take_origin_tools(&config.name, &mut meta);
                let validated = discovered
                    .skills
                    .into_iter()
                    .map(SkillProviderEntry::into_validated)
                    .collect::<Vec<_>>();
                let minted = aggregate::mint_proxied_entries(&config, &validated, Some(&meta));
                aggregated.excluded_count += minted.excluded_count;
                aggregated.excluded_uris.extend(minted.excluded_uris);
                aggregated
                    .entries
                    .extend(context.scope.held(minted.entries));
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
    let provider_limit = if context.scope.only_skills.is_some() {
        limits::MAX_SKILLS_PER_UPSTREAM
    } else {
        limit
    };
    let has_upstreams = !configs.is_empty();
    let mut results = stream::iter(configs)
        .map(|config| {
            let pool = Arc::clone(&pool);
            let subject = subject.clone();
            async move {
                let provider = SepSkillProvider::new(Arc::clone(&pool), config.clone(), subject);
                (config, provider.search(query, provider_limit).await)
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
                let mut meta = origin_meta(&config.name, &pool, &context.scope).await;
                aggregated.take_origin_tools(&config.name, &mut meta);
                let validated = entries
                    .skills
                    .into_iter()
                    .map(SkillProviderEntry::into_validated)
                    .collect::<Vec<_>>();
                let minted = aggregate::mint_proxied_entries(&config, &validated, Some(&meta));
                aggregated.excluded_count += minted.excluded_count;
                aggregated.excluded_uris.extend(minted.excluded_uris);
                completed.insert(config.name.clone(), context.scope.held(minted.entries));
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
    scope: &SkillCallerScope,
) -> serde_json::Map<String, serde_json::Value> {
    let access = scope.tool_access();
    let reachable = if access == ToolAccess::Direct && !scope.skill_only_servers.contains(origin) {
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
mod tests;

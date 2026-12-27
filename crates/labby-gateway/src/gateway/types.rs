use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use tokio::sync::mpsc;

use labby_runtime::gateway_config::ImportSource;

#[derive(Debug, Clone, Serialize, JsonSchema, Deserialize, PartialEq, Eq)]
pub struct ResourceLeaseReleaseView {
    pub released: bool,
}

/// Surface-neutral notification handle for catalog changes.
///
/// The dispatch layer calls this after gateway reload/add/remove to inform
/// connected transports (e.g. MCP peers) that tools, resources, or prompts
/// have changed.  The concrete implementation lives in the MCP surface
/// (`mcp/server.rs`) so that `rmcp::Peer` never leaks into dispatch.
/// A catalog diff plus the emitting site that produced it.
///
/// The `source` rides with the diff so the MCP peer fanout can attribute every
/// `tools/list_changed` it sends. Without it the fanout sees an anonymous
/// stream of diffs and notification churn is undiagnosable — see
/// `labby_runtime::catalog_notify` for the label vocabulary.
///
/// Deliberately not `Serialize`: `GatewayCatalogDiff` is the wire/DTO shape
/// returned to callers, and this wrapper is internal plumbing.
#[derive(Clone, Debug)]
pub struct CatalogChangeEvent {
    pub diff: GatewayCatalogDiff,
    pub source: &'static str,
}

#[derive(Clone, Debug)]
pub struct CatalogChangeNotifier {
    tx: mpsc::UnboundedSender<CatalogChangeEvent>,
}

impl CatalogChangeNotifier {
    #[must_use]
    pub fn new(tx: mpsc::UnboundedSender<CatalogChangeEvent>) -> Self {
        Self { tx }
    }

    pub fn notify_catalog_changes(&self, diff: &GatewayCatalogDiff, source: &'static str) {
        let event = CatalogChangeEvent {
            diff: diff.clone(),
            source,
        };
        if let Err(err) = self.tx.send(event) {
            tracing::warn!(
                surface = "dispatch",
                service = "gateway",
                action = "catalog.notify",
                source,
                tools_changed = diff.tools_changed,
                resources_changed = diff.resources_changed,
                prompts_changed = diff.prompts_changed,
                error = %err,
                "failed to enqueue catalog-change notification"
            );
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, JsonSchema, Deserialize)]
pub struct GatewayConfigView {
    pub name: String,
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub url: Option<String>,
    /// Configured agent host address of a linked Labby; absent when the
    /// relay works it out from `url`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_host_url: Option<String>,
    #[serde(default)]
    pub command: Option<String>,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub bearer_token_env: Option<String>,
    /// Stdio child environment variable names whose values are write-only
    /// secrets in the credential file. Values are never returned.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub secret_env: Vec<String>,
    #[serde(default)]
    pub oauth_enabled: bool,
    #[serde(default)]
    pub proxy_resources: bool,
    #[serde(default)]
    pub proxy_prompts: bool,
    #[serde(default)]
    pub expose_tools: Option<Vec<String>>,
    #[serde(default)]
    pub expose_resources: Option<Vec<String>>,
    #[serde(default)]
    pub expose_prompts: Option<Vec<String>>,
    /// Whether this upstream proxies Agent Skills (SEP-2640). Projected like
    /// its `proxy_*` siblings so an operator can see the setting without
    /// reading `config.toml`; unlike them it defaults to false.
    #[serde(default)]
    pub proxy_skills: bool,
    /// Whether this upstream's MCP App widgets are trusted for proxying.
    #[serde(default)]
    pub proxy_apps: bool,
    /// Whether people who are not administrators may use this upstream with
    /// the installation's access.
    #[serde(default)]
    pub share_with_members: bool,
    /// Derived: only administrators reach this upstream outside a protected
    /// route that names it, because it uses the installation's access and is
    /// not shared.
    #[serde(default)]
    pub admin_only: bool,
    #[serde(default)]
    pub expose_skills: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub code_mode_hint: Option<String>,
    #[serde(default)]
    pub code_mode_enabled: bool,
    /// Set when this server was imported from an external config; absent for manual entries.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub imported_from: Option<ImportSource>,
}

/// A server discovered from an external MCP config but not yet imported.
#[derive(Debug, Clone, Serialize, JsonSchema, Deserialize)]
pub struct DiscoveredServerView {
    pub name: String,
    /// Which client config type it was found in (e.g. "cursor", "vscode", "gemini").
    pub source_client: String,
    /// Absolute path to the config file.
    pub source_path: String,
    /// Transport kind.
    pub transport: McpClientTransportType,
    /// First token of the command (stdio only).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub command_preview: Option<String>,
    /// URL (http only).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub url_preview: Option<String>,
    /// Number of env keys present (values are not shown).
    pub env_key_count: usize,
    /// True if a server with this name is already in the gateway config.
    pub already_configured: bool,
    /// Stable hash of the discovered transport target.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transport_fingerprint: Option<String>,
    /// True if this discovered server matches a prior operator deletion.
    #[serde(default)]
    pub tombstoned: bool,
}

/// Redacted diagnostics returned when `gateway.discover` is called with `explain`.
#[derive(Debug, Clone, Serialize, JsonSchema, Deserialize)]
pub struct DiscoveryExplanationView {
    pub scanned_clients: Vec<String>,
    pub matched_paths: Vec<String>,
    pub discovered_by_client: std::collections::BTreeMap<String, usize>,
    pub duplicates_omitted: usize,
}

/// Explained discovery result. The ordinary action retains its array response.
#[derive(Debug, Clone, Serialize, JsonSchema, Deserialize)]
pub struct ExplainedDiscoveryView {
    pub servers: Vec<DiscoveredServerView>,
    pub explanation: DiscoveryExplanationView,
}

/// One operator-deleted imported upstream that suppresses future auto-imports.
#[derive(Debug, Clone, Serialize, JsonSchema, Deserialize)]
pub struct ImportTombstoneView {
    pub name: String,
    pub source_client: String,
    pub source_path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub server_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transport_fingerprint: Option<String>,
    pub removed_at: String,
}

/// Why a server was skipped during `gateway.import`.
#[derive(Debug, Clone, Serialize, JsonSchema, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ImportSkipReason {
    AlreadyConfigured,
    Conflict,
    Tombstoned,
}

/// One skipped entry from a `gateway.import` call.
#[derive(Debug, Clone, Serialize, JsonSchema, Deserialize)]
pub struct ImportSkipView {
    pub name: String,
    pub reason: ImportSkipReason,
}

/// One error entry from a `gateway.import` call.
#[derive(Debug, Clone, Serialize, JsonSchema, Deserialize)]
pub struct ImportErrorView {
    pub name: String,
    pub message: String,
}

/// Structured result returned by `gateway.import`.
#[derive(Debug, Clone, Default, Serialize, JsonSchema, Deserialize)]
pub struct ImportResultView {
    pub imported: Vec<GatewayView>,
    /// Redacted entries that would be imported when `dry_run` is true.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub planned: Vec<ImportPlanView>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub skipped: Vec<ImportSkipView>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub errors: Vec<ImportErrorView>,
}

#[derive(Debug, Clone, Serialize, JsonSchema, Deserialize, PartialEq, Eq)]
pub struct ImportPlanView {
    pub name: String,
    pub source_client: String,
    pub source_path: String,
    pub transport: McpClientTransportType,
}

#[derive(Debug, Clone, Default, Serialize, JsonSchema, Deserialize)]
pub struct PendingDiscoveryOutcome {
    pub queued: usize,
    pub skipped: usize,
}

#[derive(Debug, Clone, Serialize, JsonSchema, Deserialize)]
pub struct PendingImportView {
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    pub source_client: String,
    pub source_path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enrichment_suggestion: Option<GatewayHintProposalView>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enrichment_suggestion_error: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, JsonSchema, Deserialize)]
pub struct GatewayHeaderRecoveryMetricsView {
    pub mismatch_detected: u64,
    pub schema_refreshes: u64,
    pub retry_successes: u64,
    pub retry_failures: u64,
}

impl GatewayHeaderRecoveryMetricsView {
    #[must_use]
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }
}

#[derive(Debug, Clone, Default, Serialize, JsonSchema, Deserialize)]
pub struct GatewayRuntimeView {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub capability_observation: Option<crate::gateway::view_models::CapabilityObservation>,
    pub name: String,
    /// Whether the shared upstream pool currently owns a live transport.
    ///
    /// Capability counts and routability health are not connection signals: a
    /// valid MCP server may advertise zero capabilities, while a seeded or
    /// cached catalog may exist without an open transport.
    #[serde(default)]
    pub connected: bool,
    #[serde(default)]
    pub tool_count: usize,
    #[serde(default)]
    pub resource_count: usize,
    #[serde(default)]
    pub prompt_count: usize,
    #[serde(default)]
    pub skill_count: usize,
    #[serde(default)]
    pub exposed_tool_count: usize,
    #[serde(default)]
    pub exposed_resource_count: usize,
    #[serde(default)]
    pub exposed_prompt_count: usize,
    #[serde(default)]
    pub exposed_skill_count: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub supports_skills: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub server_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub server_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub protocol_version: Option<String>,
    #[serde(default)]
    pub last_error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dependency_hint: Option<DependencyHintView>,
    /// Cumulative SEP-2243 header-schema self-healing activity for this
    /// upstream. Omitted while all counters are zero.
    #[serde(
        default,
        skip_serializing_if = "GatewayHeaderRecoveryMetricsView::is_empty"
    )]
    pub header_recovery: GatewayHeaderRecoveryMetricsView,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, JsonSchema, Deserialize)]
pub struct DependencyHintView {
    pub code: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub package_hint: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub install_command: Option<String>,
    pub redacted_tail: String,
    pub truncated: bool,
}

#[derive(Debug, Clone, Default, Serialize, JsonSchema, Deserialize)]
pub struct GatewayView {
    pub config: GatewayConfigView,
    pub runtime: GatewayRuntimeView,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enrichment_suggestion: Option<GatewayHintProposalView>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enrichment_suggestion_error: Option<String>,
}

#[derive(Debug, Clone, Copy, Default, Serialize, JsonSchema, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum GatewayEnrichmentProvider {
    #[default]
    Deterministic,
    Claude,
    Codex,
}

#[derive(Debug, Clone, Copy, Serialize, JsonSchema, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum GatewayHintProposalStatus {
    Suggested,
    Existing,
    MetadataInsufficient,
}

#[derive(Debug, Clone, Serialize, JsonSchema, Deserialize, PartialEq, Eq)]
pub struct GatewayHintProposalView {
    pub upstream: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hint: Option<String>,
    pub status: GatewayHintProposalStatus,
    pub metadata_hash: String,
    pub provider: GatewayEnrichmentProvider,
    pub tool_count: usize,
    pub resource_count: usize,
    pub prompt_count: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub existing_hint: Option<String>,
}

#[derive(Debug, Clone, Serialize, JsonSchema, Deserialize, PartialEq, Eq)]
pub struct GatewayEnrichmentPreviewView {
    pub provider: GatewayEnrichmentProvider,
    pub stats: GatewayEnrichmentPreviewStatsView,
    pub proposals: Vec<GatewayHintProposalView>,
}

#[derive(Debug, Clone, Copy, Default, Serialize, JsonSchema, Deserialize, PartialEq, Eq)]
pub struct GatewayEnrichmentPreviewStatsView {
    pub bytes: usize,
    pub upstream_count: usize,
    pub tool_count: usize,
    pub truncated: bool,
}

#[derive(Debug, Clone, Serialize, JsonSchema, Deserialize, PartialEq, Eq)]
pub struct GatewayHintApplyView {
    pub upstream: String,
    pub hint: String,
    pub applied: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous_hint: Option<String>,
}

#[derive(Debug, Clone, Serialize, JsonSchema, Deserialize, PartialEq)]
pub struct GatewayUsageToolCount {
    pub upstream: String,
    pub tool: String,
    pub capability: String,
    pub operation: String,
    pub subject_scoped: bool,
    pub calls: i64,
    pub failed: i64,
}

#[derive(Debug, Clone, Serialize, JsonSchema, Deserialize, PartialEq)]
pub struct GatewayUsageActorCount {
    pub actor: String,
    pub calls: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attribution: Option<labby_runtime::usage_actor::UsageAttribution>,
}

#[derive(Debug, Clone, Serialize, JsonSchema, Deserialize, PartialEq, Eq)]
pub struct GatewayUsageAttributionFilters {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, JsonSchema, Deserialize, PartialEq)]
pub struct GatewayUsageErrorCount {
    pub kind: String,
    pub calls: i64,
}

#[derive(Debug, Clone, Serialize, JsonSchema, Deserialize, PartialEq)]
pub struct GatewayUsageUpstreamCount {
    pub upstream: String,
    pub calls: i64,
    pub failed: i64,
    /// Mean latency of this upstream's calls in the window, in milliseconds.
    #[serde(default)]
    pub avg_elapsed_ms: f64,
    /// Median latency of this upstream's calls in the window, in milliseconds.
    #[serde(default)]
    pub p50_elapsed_ms: i64,
}

#[derive(Debug, Clone, Serialize, JsonSchema, Deserialize, PartialEq)]
pub struct GatewayUsageLatencyStat {
    pub upstream: String,
    pub tool: String,
    pub capability: String,
    pub operation: String,
    pub subject_scoped: bool,
    pub avg_elapsed_ms: f64,
}

#[derive(Debug, Clone, Serialize, JsonSchema, Deserialize, PartialEq)]
pub struct GatewayUsageTimeBucket {
    pub ts_unix: i64,
    pub calls: i64,
    pub failed: i64,
    pub outcomes: Vec<GatewayUsageErrorCount>,
}

#[derive(Debug, Clone, Serialize, JsonSchema, Deserialize, PartialEq, Eq)]
pub struct GatewayUsageHourCount {
    pub hour: u8,
    pub calls: i64,
}

#[derive(Debug, Clone, Serialize, JsonSchema, Deserialize, PartialEq, Eq)]
pub struct GatewayUsageToolFacet {
    pub upstream: String,
    pub tool: String,
}

#[derive(Debug, Clone, Default, Serialize, JsonSchema, Deserialize, PartialEq, Eq)]
pub struct GatewayUsageFacets {
    pub tools: Vec<GatewayUsageToolFacet>,
    pub capabilities: Vec<String>,
    pub operations: Vec<String>,
    pub subject_scopes: Vec<bool>,
    pub actors: Vec<String>,
    pub upstreams: Vec<String>,
    pub outcomes: Vec<String>,
}

#[derive(Debug, Clone, Serialize, JsonSchema, Deserialize, PartialEq)]
pub struct GatewayUsageMetricsView {
    pub window_total_calls: i64,
    pub total_calls: i64,
    pub error_calls: i64,
    pub avg_elapsed_ms: f64,
    pub p50_elapsed_ms: i64,
    pub p95_elapsed_ms: i64,
    pub p99_elapsed_ms: i64,
    pub distinct_tools: i64,
    pub distinct_actors: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attribution_filters: Option<GatewayUsageAttributionFilters>,
    #[serde(default)]
    pub actor_populations: std::collections::BTreeMap<String, i64>,
    pub peak_per_min: i64,
    pub top_tools: Vec<GatewayUsageToolCount>,
    pub least_tools: Vec<GatewayUsageToolCount>,
    pub top_actors: Vec<GatewayUsageActorCount>,
    pub slowest_tools: Vec<GatewayUsageLatencyStat>,
    pub errors: Vec<GatewayUsageErrorCount>,
    pub upstreams: Vec<GatewayUsageUpstreamCount>,
    pub hourly: Vec<GatewayUsageHourCount>,
    pub timeseries: Vec<GatewayUsageTimeBucket>,
    /// Top-four upstream series sharing the total series read snapshot; absent unless requested.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub upstream_timeseries:
        Option<std::collections::BTreeMap<String, Vec<GatewayUsageTimeBucket>>>,
    /// Calls by inbound client identity, network origin and upstream; present
    /// only when `include_client_edges` was requested.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_edges: Option<Vec<GatewayUsageClientEdge>>,
    /// `true` when `client_edges` was cut at 500 rows.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_edges_truncated: Option<bool>,
    pub facets: GatewayUsageFacets,
}

/// One (client identity, network origin, upstream) aggregate. Identity fields
/// are the redacted actor tag and self-declared client labels; descriptive only.
#[derive(Debug, Clone, Serialize, JsonSchema, Deserialize, PartialEq)]
pub struct GatewayUsageClientEdge {
    pub inbound_actor: Option<String>,
    pub client_name: Option<String>,
    pub client_version: Option<String>,
    pub authorized_client_id: Option<String>,
    pub network_origin: Option<String>,
    pub agent_id: Option<String>,
    pub upstream: String,
    pub calls: i64,
    pub failed: i64,
    pub avg_elapsed_ms: f64,
}

#[derive(Debug, Clone, Serialize, JsonSchema, Deserialize, PartialEq)]
pub struct GatewayUsageCallView {
    /// Stable SQLite row ID for this retained call row.
    pub id: i64,
    pub ts_unix: i64,
    pub upstream: String,
    pub tool: String,
    pub capability: String,
    pub operation: String,
    pub subject_scoped: bool,
    pub actor: String,
    pub outcome: String,
    pub elapsed_ms: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub response_bytes: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attribution: Option<labby_runtime::usage_actor::UsageAttribution>,
}

#[derive(Debug, Clone, Serialize, JsonSchema, Deserialize, PartialEq)]
pub struct GatewayUsageCallsView {
    pub calls: Vec<GatewayUsageCallView>,
    /// Insertion-order marker for an unfiltered head poll. `Some(None)` is an
    /// empty table; absent on filtered, scoped, or paginated responses.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latest_ingested_call_id: Option<Option<i64>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attribution_filters: Option<GatewayUsageAttributionFilters>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total_matching: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_cursor: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum McpClientTransportType {
    Http,
    Stdio,
}

#[derive(Debug, Clone, Serialize, JsonSchema, Deserialize)]
pub struct McpClientConfigView {
    pub name: String,
    pub r#type: McpClientTransportType,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub args: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub env: Option<std::collections::HashMap<String, String>>,
}

#[derive(Debug, Clone, Default, Serialize, JsonSchema, Deserialize)]
pub struct GatewayCatalogDiff {
    #[serde(default)]
    pub tools_changed: bool,
    #[serde(default)]
    pub resources_changed: bool,
    #[serde(default)]
    pub prompts_changed: bool,
}

#[derive(Debug, Clone, Default, Serialize, JsonSchema, Deserialize)]
pub struct ServiceConfigFieldView {
    pub name: String,
    #[serde(default)]
    pub present: bool,
    #[serde(default)]
    pub secret: bool,
    #[serde(default)]
    pub value_preview: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, JsonSchema, Deserialize)]
pub struct ServiceConfigView {
    pub service: String,
    #[serde(default)]
    pub configured: bool,
    #[serde(default)]
    pub fields: Vec<ServiceConfigFieldView>,
}

#[derive(Debug, Clone, Default, Serialize, JsonSchema, Deserialize)]
pub struct ServiceActionView {
    pub name: String,
    pub description: String,
    #[serde(default)]
    pub destructive: bool,
}

#[derive(Debug, Clone, Default, Serialize, JsonSchema, Deserialize)]
pub struct GatewayToolExposureRowView {
    pub name: String,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub exposed: bool,
    #[serde(default)]
    pub matched_by: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, JsonSchema, Deserialize)]
pub struct GatewayCleanupMatchView {
    pub pattern: String,
    #[serde(default)]
    pub pids: Vec<u32>,
}

#[derive(Debug, Clone, Default, Serialize, JsonSchema, Deserialize)]
pub struct GatewayCleanupView {
    pub upstream: String,
    #[serde(default)]
    pub aggressive: bool,
    #[serde(default)]
    pub dry_run: bool,
    #[serde(default)]
    pub gateway_matched: usize,
    #[serde(default)]
    pub local_matched: usize,
    #[serde(default)]
    pub aggressive_matched: usize,
    #[serde(default)]
    pub gateway_killed: usize,
    #[serde(default)]
    pub local_killed: usize,
    #[serde(default)]
    pub aggressive_killed: usize,
    #[serde(default)]
    pub gateway_matches: Vec<GatewayCleanupMatchView>,
    #[serde(default)]
    pub local_matches: Vec<GatewayCleanupMatchView>,
    #[serde(default)]
    pub aggressive_matches: Vec<GatewayCleanupMatchView>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, JsonSchema, Deserialize)]
pub struct GatewayRuntimeOwnerView {
    pub surface: String,
    #[serde(default)]
    pub subject: Option<String>,
    #[serde(default)]
    pub request_id: Option<String>,
    #[serde(default)]
    pub session_id: Option<String>,
    #[serde(default)]
    pub client_name: Option<String>,
    #[serde(default)]
    pub raw: Option<String>,
}

/// One retained inbound MCP client observation on this gateway's `/mcp`
/// endpoint. See `labby_runtime::client_registry::ConnectedClient` — this is
/// its dispatch-layer view projection (same field shape today; kept as a
/// distinct type so the dispatch layer's serialization contract doesn't
/// couple directly to the shared runtime crate's internal type).
///
/// Observation history, not a strict liveness guarantee — see
/// `labby_runtime::client_registry` module docs.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, JsonSchema, Deserialize)]
pub struct GatewayClientView {
    #[serde(default)]
    pub subject: Option<String>,
    #[serde(default)]
    pub authorized_client_id: Option<String>,
    #[serde(default)]
    pub client_name: Option<String>,
    #[serde(default)]
    pub client_version: Option<String>,
    pub transport: String,
    pub connected_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_seen_at: Option<String>,
    #[serde(default)]
    pub observation_count: u64,
    /// Client IP as text, or `local`; descriptive only, never authority.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub network_origin: Option<String>,
    /// Self-declared HTTP `User-Agent`; descriptive only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user_agent: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, JsonSchema, Deserialize)]
pub struct GatewayMcpRuntimeView {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub capability_observation: Option<crate::gateway::view_models::CapabilityObservation>,
    #[serde(default, skip_serializing_if = "std::collections::HashMap::is_empty")]
    pub notification_incidents: std::collections::HashMap<String, String>,
    pub name: String,
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub connected: bool,
    #[serde(default)]
    pub discovered_tool_count: usize,
    #[serde(default)]
    pub exposed_tool_count: usize,
    #[serde(default)]
    pub discovered_resource_count: usize,
    #[serde(default)]
    pub exposed_resource_count: usize,
    #[serde(default)]
    pub discovered_prompt_count: usize,
    #[serde(default)]
    pub exposed_prompt_count: usize,
    #[serde(default)]
    pub discovered_skill_count: usize,
    #[serde(default)]
    pub exposed_skill_count: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub supports_skills: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub server_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub server_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub protocol_version: Option<String>,
    #[serde(default)]
    pub likely_stale_count: usize,
    #[serde(default)]
    pub pid: Option<u32>,
    #[serde(default)]
    pub pgid: Option<u32>,
    #[serde(default)]
    pub age_seconds: Option<u64>,
    #[serde(default)]
    pub origin: Option<String>,
    #[serde(default)]
    pub owner: Option<GatewayRuntimeOwnerView>,
    #[serde(default)]
    pub transport: Option<String>,
    #[serde(default)]
    pub target: Option<String>,
    #[serde(default)]
    pub runtime_state_path: Option<String>,
    #[serde(default)]
    pub reconciled_at: Option<String>,
}

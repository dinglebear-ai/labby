//! Aggregation query parameters and result shapes for `gateway.usage.*`.

/// Default page size for `gateway.usage.calls` when the caller omits `limit`.
/// Applied at the params→query mapping layer (`gateway/manager/usage.rs`)
/// since `UsageCallsQuery.limit` is non-optional `usize`.
pub const DEFAULT_CALLS_LIMIT: usize = 100;
/// Hard cap on `UsageCallsQuery.limit`. Enforced both where the query is
/// constructed (`gateway/manager/usage.rs`) and, defense-in-depth, directly in
/// `UsageStore::list_calls` so the store never trusts an unbounded limit
/// regardless of what constructs the query.
pub const MAX_CALLS_LIMIT: usize = 1000;
/// Max buckets returned by one aggregate metrics query.
pub const MAX_METRICS_BUCKETS: usize = 168;
/// Maximum rows an exact aggregate request may inspect. Callers can narrow the
/// time window or add filters when a deployment retains more telemetry. Sized so a
/// busy gateway (about 25,000 calls a day) can still read a full month; a query at
/// the ceiling takes several seconds, so it stays a fail-closed bound.
pub const MAX_METRICS_MATCHING_ROWS: i64 = 1_000_000;
/// Maximum values returned for each optional filter facet.
pub const MAX_METRICS_FACETS: i64 = 1_000;

#[derive(Debug, Clone, Default)]
pub struct UsageMetricsQuery {
    pub since_unix: Option<i64>,
    pub until_unix: Option<i64>,
    pub upstream: Option<String>,
    pub tool: Option<String>,
    pub capability: Option<String>,
    pub operation: Option<String>,
    pub subject_scoped: Option<bool>,
    pub actor: Option<String>,
    pub client_name: Option<String>,
    pub client_version: Option<String>,
    pub agent_id: Option<String>,
    pub outcome: Option<String>,
    pub search: Option<String>,
    pub bucket_count: usize,
    /// Optional IANA zone name used for DST-correct local-hour aggregation.
    pub timezone: Option<String>,
    /// Fixed minutes east of UTC, used when no IANA zone is supplied.
    pub timezone_offset_minutes: i32,
    pub include_facets: bool,
    /// Opt-in top-four upstream buckets from the same transaction as totals.
    pub include_upstream_timeseries: bool,
    /// Opt-in client-to-upstream breakdown (bounded to `MAX_CLIENT_EDGES`).
    pub include_client_edges: bool,
    /// Route-scope enforcement: when `Some`, results are restricted to these
    /// upstream names regardless of `upstream`. `None` means unscoped (root
    /// caller). See `gateway/manager/usage.rs`.
    pub allowed_upstreams: Option<Vec<String>>,
}

#[derive(Debug, Clone, Default)]
pub struct UsageCallsQuery {
    pub since_unix: Option<i64>,
    pub until_unix: Option<i64>,
    pub upstream: Option<String>,
    pub tool: Option<String>,
    pub capability: Option<String>,
    pub operation: Option<String>,
    pub subject_scoped: Option<bool>,
    pub actor: Option<String>,
    pub client_name: Option<String>,
    pub client_version: Option<String>,
    pub agent_id: Option<String>,
    pub outcome: Option<String>,
    pub search: Option<String>,
    /// See `UsageMetricsQuery::allowed_upstreams`.
    pub allowed_upstreams: Option<Vec<String>>,
    pub limit: usize,
    pub cursor: Option<UsageCursor>,
    pub include_total: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UsageCursor {
    pub ts_unix: i64,
    pub id: i64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct UsageToolCount {
    pub upstream: String,
    pub tool: String,
    pub capability: String,
    pub operation: String,
    pub subject_scoped: bool,
    pub calls: i64,
    pub failed: i64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct UsageActorCount {
    /// `"unattributed"` for calls with no OAuth subject.
    pub actor: String,
    pub calls: i64,
    pub attribution: Option<labby_runtime::usage_actor::UsageAttribution>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct UsageErrorCount {
    pub kind: String,
    pub calls: i64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct UsageOutcomeCount {
    pub kind: String,
    pub calls: i64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct UsageUpstreamCount {
    pub upstream: String,
    pub calls: i64,
    pub failed: i64,
    /// Mean `elapsed_ms` over this upstream's calls in the window.
    pub avg_elapsed_ms: f64,
    /// Nearest-rank median `elapsed_ms` over this upstream's calls in the window.
    pub p50_elapsed_ms: i64,
}

/// One (client identity, network origin, upstream) aggregate in the window.
#[derive(Debug, Clone, PartialEq)]
pub struct UsageClientEdge {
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

/// Row cap for the client breakdown; one extra row is read to detect truncation.
pub const MAX_CLIENT_EDGES: usize = 500;

#[derive(Debug, Clone, PartialEq)]
pub struct UsageLatencyStat {
    pub upstream: String,
    pub tool: String,
    pub capability: String,
    pub operation: String,
    pub subject_scoped: bool,
    pub avg_elapsed_ms: f64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct UsageTimeBucket {
    pub ts_unix: i64,
    pub calls: i64,
    pub failed: i64,
    pub outcomes: Vec<UsageOutcomeCount>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct UsageHourCount {
    pub hour: u8,
    pub calls: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UsageToolFacet {
    pub upstream: String,
    pub tool: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct UsageFacets {
    pub tools: Vec<UsageToolFacet>,
    pub capabilities: Vec<String>,
    pub operations: Vec<String>,
    pub subject_scopes: Vec<bool>,
    pub actors: Vec<String>,
    pub upstreams: Vec<String>,
    pub outcomes: Vec<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct UsageMetrics {
    pub window_total_calls: i64,
    pub total_calls: i64,
    pub error_calls: i64,
    pub avg_elapsed_ms: f64,
    pub p50_elapsed_ms: i64,
    pub p95_elapsed_ms: i64,
    pub p99_elapsed_ms: i64,
    pub distinct_tools: i64,
    pub distinct_actors: i64,
    pub actor_populations: std::collections::BTreeMap<String, i64>,
    pub peak_per_min: i64,
    pub top_tools: Vec<UsageToolCount>,
    pub least_tools: Vec<UsageToolCount>,
    pub top_actors: Vec<UsageActorCount>,
    pub slowest_tools: Vec<UsageLatencyStat>,
    pub errors: Vec<UsageErrorCount>,
    pub upstreams: Vec<UsageUpstreamCount>,
    pub hourly: Vec<UsageHourCount>,
    pub timeseries: Vec<UsageTimeBucket>,
    pub upstream_timeseries: Option<std::collections::BTreeMap<String, Vec<UsageTimeBucket>>>,
    /// `Some((edges, truncated))` only when `include_client_edges` was set.
    pub client_edges: Option<(Vec<UsageClientEdge>, bool)>,
    pub facets: UsageFacets,
}

#[derive(Debug, Clone, PartialEq)]
pub struct UpstreamCallRecordView {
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
    pub response_bytes: Option<i64>,
    pub attribution: Option<labby_runtime::usage_actor::UsageAttribution>,
}

pub(super) const TOP_N: usize = 10;

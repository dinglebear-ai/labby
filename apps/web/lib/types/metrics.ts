/**
 * Gateway usage-metrics contract.
 *
 * The dashboard composes three sources:
 *   - servers / tools   → `useGateways()`        (existing)
 *   - devices / nodes   → `fetchFleetDevices()`  (existing)
 *   - activity metrics  → `fetchDashboardMetrics()` (this module's shape)
 *
 * Dashboard analytics come from complete-window SQL aggregates returned by
 * `gateway.usage.metrics`; bounded `gateway.usage.calls` pages are reserved for
 * recent-call explorers and detail drawers. Dimensions the gateway does not
 * record are identified by `DashboardMetrics.collected`.
 */

/** Rolling activity windows exposed by the web console. Durable retention is 30 days. */
export const METRICS_WINDOWS = ['1h', '24h', '7d', '30d'] as const
export type MetricsWindow = (typeof METRICS_WINDOWS)[number]

/** An upstream target ranked by call volume within the window. */
export interface ToolUsageEntry {
  /** Stable upstream / target identity used for drill-downs. */
  name: string
  /** Optional unique row identity when one target is split across dimensions. */
  id?: string
  /** Optional display label carrying capability / scope qualifiers. */
  label?: string
  /** Total dispatched calls in the window. */
  calls: number
  /** Calls that returned a non-`ok` outcome. */
  failed: number
}

/** An agent / device ranked by activity within the window. */
export interface AgentUsageEntry {
  /** Stable identity — subject, session, or source node id. */
  id: string
  /** Durable redacted actor tag used by usage queries. */
  filter_id?: string
  /** Human label (falls back to a truncated id). */
  label: string
  /** Origin surface for the activity. */
  kind: ActorKind
  /** Total dispatched calls attributed to this identity. */
  calls: number
  /** Raw server attribution used to construct an exact drill target. */
  attribution?: UsageAttribution | null
}

/** Facets the "most active" list can be grouped by. Agents, devices, and source
 * IPs are distinct populations — never mix their counts in one ranking. */
export type ActorKind = 'agent' | 'device' | 'ip' | 'subject' | 'client' | 'unknown'

/** Additive attribution recorded by gateway usage schema v3. */
export interface UsageAttribution {
  inbound_actor?: string | null
  actor_kind?: string | null
  surface?: string | null
  client_name?: string | null
  client_version?: string | null
  agent_id?: string | null
  task_id?: string | null
  harness_id?: string | null
  upstream_subject_tag?: string | null
}

/** Exact optional dimensions accepted and echoed by gateway usage queries. */
export interface UsageAttributionFilters {
  client_name?: string
  client_version?: string
  agent_id?: string
}

export interface AttributionDrillFilter extends UsageAttributionFilters {
  actor: string
}

export interface ActorDrillTarget {
  type: 'agent'
  filter: AttributionDrillFilter
  label: string
  kind: ActorKind
}

/** One ranked actor within a single facet. */
export interface ActorUsageEntry {
  id: string
  filter_id?: string
  detail?: string
  label: string
  kind: ActorKind
  calls: number
  attribution?: UsageAttribution | null
}

/** A ranked population for one actor facet. */
export interface ActorFacet {
  /** Distinct actors of this kind active in the window. */
  active: number
  /** Busiest actors, sorted by `calls` desc. */
  top: ActorUsageEntry[]
}

/** One time bucket of the call-volume series. */
export interface MetricsBucket {
  /** Bucket start, epoch ms. */
  ts: number
  /** Total calls in the bucket. */
  calls: number
  /** Failed calls in the bucket. */
  failed: number
  /** Server-classified outcome counts. Absent when connected to an older gateway. */
  outcomes?: ErrorKindCount[]
}

export interface DashboardMetrics {
  window: MetricsWindow
  /** Non-fatal collection failures that make some dimensions unavailable. */
  sampleProvenance?: string
  warnings?: string[]
  /** Window bounds, epoch ms. */
  since_ms: number
  until_ms: number

  /** Whether a metric dimension is available from durable usage or retained observability. */
  collected: {
    tokens: boolean
    surfaces: boolean
    fan_out: boolean
    actor_kinds: boolean
    /** True when durable dashboard analytics cover the complete selected window. */
    complete_window_analytics: boolean
  }

  tool_calls: {
    total: number
    failed: number
    succeeded: number
  }

  tools: {
    /** Most-used tools, sorted by `calls` desc. */
    top: ToolUsageEntry[]
    /** Least-used tools (non-zero), sorted by `calls` asc. */
    least: ToolUsageEntry[]
    /** Distinct tools dispatched in the window. */
    distinct: number
  }

  tokens: {
    input: number
    output: number
    total: number
    /** Average over token-bearing dispatch events, rounded. */
    avg_per_call: number
  }

  /** "Most active" split into distinct populations — agents, devices, and
   * source IPs are ranked separately, never compared in one count. */
  actors: {
    agent: ActorFacet
    device: ActorFacet
    ip: ActorFacet
    subject?: ActorFacet
    client?: ActorFacet
    unknown?: ActorFacet
  }

  /** Code Mode `execute` fan-out — runs that dispatch >=1 upstream callTool(). */
  fan_out: {
    runs: number
    total_calls: number
    avg_calls_per_run: number
    max_calls_in_run: number
    /** Share of execute runs that hit the wall-clock timeout (0–1). */
    timeout_rate: number
    /** Share of runs whose result was truncated to the envelope budget (0–1). */
    truncation_rate: number
    /** Artifacts written by execute runs in the window. */
    artifact_writes: number
  }

  /** Dispatch latency, ms. Percentiles over every call in the window. */
  latency: {
    p50: number
    p95: number
    p99: number
    avg: number
    /** Slowest tools by average latency. */
    slowest: LatencyStat[]
  }

  /** Failure breakdown by stable error kind. */
  errors: {
    total: number
    by_kind: ErrorKindCount[]
  }

  /** Call volume by origin surface (MCP / API / CLI / Web). */
  surfaces: SurfaceCount[]

  /** Token spend grouped by tool — cost attribution. */
  tokens_by_tool: TokenByTool[]

  /** Call volume grouped by upstream server. */
  upstreams: UpstreamUsage[]

  /** Throughput summary. */
  throughput: {
    peak_per_min: number
    avg_per_min: number
    /** Hour of day (0–23, local) with the most calls. */
    busiest_hour: number
  }

  /** Calls by hour of day (0–23) — activity rhythm / heat strip. */
  hourly: HourBucket[]

  /** Distinct agents first seen in the window vs. seen before. */
  agents_seen: {
    new: number
    returning: number
  }

  /** Call-volume series for the window, oldest bucket first. */
  timeseries: MetricsBucket[]
}

export interface LatencyStat {
  name: string
  avg_ms: number
}

export interface ErrorKindCount {
  kind: string
  count: number
}

export interface SurfaceCount {
  surface: CallSurface
  calls: number
}

export interface TokenByTool {
  name: string
  tokens: number
}

export interface UpstreamUsage {
  name: string
  calls: number
  failed: number
  /** Mean latency of this upstream's calls in the window; absent when the backend omits it. */
  avgMs?: number
  /** Median latency of this upstream's calls in the window; absent from older gateways. */
  p50Ms?: number
}

export interface HourBucket {
  /** Hour of day, 0–23. */
  hour: number
  calls: number
}

// ── Drill-down ─────────────────────────────────────────────────────────────

export type CallOutcome = 'ok' | 'failed'
export type CallSurface = 'mcp' | 'api' | 'cli' | 'web' | 'core_runtime' | 'acp' | 'dispatch' | 'node' | (string & {})

/** A single dispatched tool call — the atom every drill-down rolls up from. */
export interface ToolCallRecord {
  id: string
  ts: number
  tool: string
  action: string | null
  /** Gateway capability family for the target, when durably collected. */
  capability?: string
  agent_id: string
  agent_label: string
  agent_kind: ActorKind
  /** Source IP the call originated from. */
  ip: string
  surface: CallSurface
  outcome: CallOutcome
  error_kind: string | null
  input_tokens: number
  output_tokens: number
  elapsed_ms: number
  /** Serialized upstream response size when the gateway received a response. */
  response_bytes?: number | null
  /** Whether the upstream connection was scoped to an OAuth subject. */
  subject_scoped?: boolean
}

/** Single-tool drill-down (drawer). */
export interface ToolDetail {
  name: string
  window: MetricsWindow
  calls: number
  failed: number
  total_tokens: number
  avg_tokens: number
  avg_elapsed_ms: number
  tokens_collected: boolean
  timeseries: MetricsBucket[]
  top_callers: AgentUsageEntry[]
  recent: ToolCallRecord[]
}

/** Single-agent/device drill-down (drawer). */
export interface AgentDetail {
  id: string
  filter: AttributionDrillFilter
  label: string
  kind: ActorKind
  window: MetricsWindow
  calls: number
  failed: number
  total_tokens: number
  tokens_collected: boolean
  tools_used: ToolUsageEntry[]
  timeseries: MetricsBucket[]
  recent: ToolCallRecord[]
}

/** Tool-call explorer filters. */
export interface ToolCallQuery {
  window: MetricsWindow
  /** Optional precise time bounds for chart-bucket drill-downs. */
  since_ms?: number
  until_ms?: number
  upstream?: string
  tool?: string
  capability?: string
  operation?: string
  subject_scoped?: boolean
  agent?: string
  client_name?: string
  client_version?: string
  agent_id?: string
  ip?: string
  outcome?: CallOutcome
  error_kind?: string
  surface?: CallSurface
  search?: string
  limit?: number
  cursor?: string
  /** Mock-only compatibility for older tests; real usage uses cursor pagination. */
  offset?: number
}

/** A page of explorer results. `total` is all calls in the window; `filtered` is after filters. */
export interface ToolCallPage {
  calls: ToolCallRecord[]
  total: number
  filtered: number
  next_cursor?: string | null
  analytics: {
    failed: number
    avg_elapsed_ms: number
    p50_elapsed_ms: number
    p95_elapsed_ms: number
    p99_elapsed_ms: number
    peak_per_min: number
    avg_per_min: number
    busiest_hour: number
    hourly: HourBucket[]
  }
  facets: ToolCallFacets
  collected: {
    actors: boolean
    ips: boolean
    surfaces: boolean
    tokens: boolean
  }
}

export interface ToolCallFacets {
  upstreams: string[]
  tools: string[]
  capabilities: string[]
  operations: string[]
  subject_scopes: boolean[]
  agents: ToolCallAgentFacet[]
  outcomes: string[]
  ips: string[]
  surfaces: string[]
}

export interface ToolCallAgentFacet {
  id: string
  label: string
}

/** One client identity × network origin × upstream aggregate from `gateway.usage.metrics` `client_edges`. */
export interface ClientEdge {
  inboundActor?: string
  clientName?: string
  clientVersion?: string
  authorizedClientId?: string
  networkOrigin?: string
  agentId?: string
  upstream: string
  calls: number
  failed: number
  avgMs: number
}

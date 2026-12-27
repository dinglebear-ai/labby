import { normalizeGatewayApiBase } from './gateway-config.ts'
import {
  assertGatewayAuthorityCurrent,
  captureGatewayAuthority,
  gatewayRequestInit,
} from './gateway-request.ts'
import { withRequestTiming } from './request-timing.ts'
import { queryServerLogs } from './server-logs-client.ts'
import type { ServerLogEntry } from '../types/traces.ts'
import type { ConnectedClient } from '../types/gateway.ts'
import { getBrowserSessionEpoch, getSessionAuthority } from '../auth/session-store.ts'
import {
  aggregateGatewayUsage,
  usageActorEntry,
  usageActorKind,
  usageActorLabel,
  type GatewayUsageCalls,
  type GatewayUsageMetrics,
} from '../dashboard/gateway-usage-adapter.ts'
import { enrichDashboardWithObservability } from '../observability/dashboard-observability.ts'
import type {
  ActorFacet,
  ActorDrillTarget,
  ActorKind,
  ActorUsageEntry,
  AgentDetail,
  AgentUsageEntry,
  CallSurface,
  ClientEdge,
  DashboardMetrics,
  MetricsBucket,
  MetricsWindow,
  ToolCallPage,
  ToolCallQuery,
  ToolCallRecord,
  ToolDetail,
  ToolUsageEntry,
  UsageAttributionFilters,
} from '../types/metrics.ts'

const USE_MOCK_DATA = process.env.NEXT_PUBLIC_MOCK_DATA === 'true'

export type MetricsRequestOptions = {
  baseUrl?: string
  token?: string
  signal?: AbortSignal
  standaloneBearerAuth?: boolean
}

export type DashboardChangeToken = { latestCallId: number | null; tsUnix: number | null }

export type DashboardLogObservation = {
  observedAt: number
  entries: ServerLogEntry[]
  truncated: boolean
}

export type DashboardLogMode = { logs: DashboardLogObservation | null; error?: string }

export class MetricsApiError extends Error {
  status: number
  code?: string

  constructor(message: string, status: number, code?: string) {
    super(message)
    this.name = 'MetricsApiError'
    this.status = status
    this.code = code
  }
}

const WINDOW_MS: Record<MetricsWindow, number> = {
  '1h': 60 * 60 * 1000,
  '24h': 24 * 60 * 60 * 1000,
  '7d': 7 * 24 * 60 * 60 * 1000,
  '30d': 30 * 24 * 60 * 60 * 1000,
}

const WINDOW_BUCKETS: Record<MetricsWindow, number> = {
  '1h': 12,
  '24h': 24,
  '7d': 14,
  '30d': 30,
}

const WINDOW_SCALE: Record<MetricsWindow, number> = { '1h': 1, '24h': 14, '7d': 78, '30d': 300 }

// ── Mock fixtures ──────────────────────────────────────────────────────────

const MOCK_TOOLS: Array<{ name: string; weight: number; failRate: number; actions: string[] }> = [
  { name: 'code_execute', weight: 26, failRate: 0.08, actions: ['call_tool'] },
  { name: 'unifi', weight: 19, failRate: 0.03, actions: ['clients.list', 'devices.list', 'health.get'] },
  { name: 'apprise', weight: 17, failRate: 0.04, actions: ['notify.send', 'config.list'] },
  { name: 'cortex', weight: 14, failRate: 0.06, actions: ['logs.search', 'logs.stats'] },
  { name: 'code_search', weight: 12, failRate: 0.02, actions: ['call_tool'] },
  { name: 'tailscale', weight: 9, failRate: 0.05, actions: ['devices.list', 'device.get'] },
  { name: 'gotify', weight: 6, failRate: 0.01, actions: ['message.send'] },
  { name: 'unraid', weight: 4, failRate: 0.09, actions: ['array.status', 'docker.list'] },
  { name: 'axon', weight: 2, failRate: 0.12, actions: ['search', 'query'] },
]

const MOCK_AGENTS: Array<{
  id: string
  label: string
  kind: 'agent' | 'device'
  weight: number
  ips: string[]
}> = [
  { id: 'claude-code', label: 'Claude Code', kind: 'agent', weight: 34, ips: ['100.64.0.10', '100.64.0.30'] },
  { id: 'codex-cli', label: 'Codex CLI', kind: 'agent', weight: 22, ips: ['100.64.0.10'] },
  { id: 'node-a', label: 'node-a', kind: 'device', weight: 18, ips: ['100.64.0.10'] },
  { id: 'zed-acp', label: 'Zed ACP', kind: 'agent', weight: 14, ips: ['100.64.0.30'] },
  { id: 'workstation-wsl', label: 'workstation-wsl', kind: 'device', weight: 8, ips: ['100.64.0.30'] },
  { id: 'agent-workstation', label: 'agent-workstation', kind: 'device', weight: 4, ips: ['100.64.0.40'] },
]

const SURFACES_BY_TOOL: Record<string, CallSurface[]> = {
  code_execute: ['mcp'],
  code_search: ['mcp'],
}
const DEFAULT_SURFACES: CallSurface[] = ['mcp', 'api', 'cli', 'web']
const ERROR_KINDS = ['rate_limited', 'auth_failed', 'not_found', 'validation_failed', 'timeout', 'server_error']

/** Tool → upstream server, for per-server traffic rollups. */
const TOOL_UPSTREAM: Record<string, string> = {
  unifi: 'network',
  apprise: 'notifications',
  axon: 'knowledge',
  code_execute: 'code-mode',
  code_search: 'code-mode',
  cortex: 'cortex',
  tailscale: 'tailscale',
  gotify: 'gotify',
  unraid: 'unraid',
}

// ── Seeded RNG (stable per window → no flicker on revalidate) ───────────────

function mulberry32(seed: number): () => number {
  let a = seed >>> 0
  return () => {
    a += 0x6d2b79f5
    let t = a
    t = Math.imul(t ^ (t >>> 15), t | 1)
    t ^= t + Math.imul(t ^ (t >>> 7), t | 61)
    return ((t ^ (t >>> 14)) >>> 0) / 4294967296
  }
}

function seedFromString(s: string): number {
  let h = 2166136261
  for (let i = 0; i < s.length; i += 1) {
    h ^= s.charCodeAt(i)
    h = Math.imul(h, 16777619)
  }
  return h >>> 0
}

function pickWeighted<T extends { weight: number }>(items: T[], r: number): T {
  const total = items.reduce((sum, item) => sum + item.weight, 0)
  let acc = r * total
  for (const item of items) {
    acc -= item.weight
    if (acc <= 0) return item
  }
  return items[items.length - 1]
}

// ── Call-stream generation (the single source for every drill-down) ─────────

const streamCache = new Map<string, ToolCallRecord[]>()

function buildCallStream(window: MetricsWindow, now: number): ToolCallRecord[] {
  const cacheKey = `${window}:${Math.floor(now / WINDOW_MS['1h'])}`
  const cached = streamCache.get(cacheKey)
  if (cached) return cached

  const rnd = mulberry32(seedFromString(`stream:${window}`))
  const target = Math.round(47 * WINDOW_SCALE[window])
  const windowMs = WINDOW_MS[window]
  const records: ToolCallRecord[] = []

  for (let i = 0; i < target; i += 1) {
    const tool = pickWeighted(MOCK_TOOLS, rnd())
    const agent = pickWeighted(MOCK_AGENTS, rnd())
    const ip = agent.ips[Math.floor(rnd() * agent.ips.length)] ?? '0.0.0.0'
    const failed = rnd() < tool.failRate
    // Triangular distribution → a believable mid-window traffic hump.
    const pos = (rnd() + rnd()) / 2
    const ts = now - windowMs + Math.floor(pos * windowMs)
    const surfaces = SURFACES_BY_TOOL[tool.name] ?? DEFAULT_SURFACES
    const isCode = tool.name.startsWith('code_')

    records.push({
      id: `call-${window}-${i}`,
      ts,
      tool: tool.name,
      action: tool.actions[Math.floor(rnd() * tool.actions.length)] ?? null,
      agent_id: agent.id,
      agent_label: agent.label,
      agent_kind: agent.kind,
      ip,
      surface: surfaces[Math.floor(rnd() * surfaces.length)] ?? 'mcp',
      outcome: failed ? 'failed' : 'ok',
      error_kind: failed ? (ERROR_KINDS[Math.floor(rnd() * ERROR_KINDS.length)] ?? 'server_error') : null,
      input_tokens: 80 + Math.floor(rnd() * 400),
      output_tokens: failed ? 20 + Math.floor(rnd() * 120) : 200 + Math.floor(rnd() * 1600),
      elapsed_ms: 30 + Math.floor(rnd() * (isCode ? 1800 : 600)),
    })
  }

  records.sort((a, b) => a.ts - b.ts)
  streamCache.set(cacheKey, records)
  return records
}

// ── Derivations ────────────────────────────────────────────────────────────

function bucketize(records: ToolCallRecord[], window: MetricsWindow, now: number): MetricsBucket[] {
  const buckets = WINDOW_BUCKETS[window]
  const windowMs = WINDOW_MS[window]
  const bucketMs = windowMs / buckets
  const start = now - windowMs
  const out: MetricsBucket[] = Array.from({ length: buckets }, (_, i) => ({
    ts: start + Math.round(bucketMs * i),
    calls: 0,
    failed: 0,
    outcomes: [],
  }))
  for (const record of records) {
    const idx = Math.min(buckets - 1, Math.max(0, Math.floor((record.ts - start) / bucketMs)))
    out[idx].calls += 1
    const kind = record.outcome === 'ok'
      ? 'succeeded'
      : mockOutcomeCategory(record.error_kind)
    if (record.outcome === 'failed') out[idx].failed += 1
    const outcomes = out[idx].outcomes!
    const outcome = outcomes.find((entry) => entry.kind === kind)
    if (outcome) outcome.count += 1
    else outcomes.push({ kind, count: 1 })
  }
  return out
}

function mockOutcomeCategory(kind: string | null): string {
  if (kind === 'timeout' || kind === 'connect_timeout') return 'timeout'
  if (kind === 'response_too_large' || kind === 'result_too_large') return 'response_too_large'
  if (kind && ['connect_error', 'connection_error', 'connection_refused', 'dns_error', 'network_error', 'bad_gateway'].includes(kind)) return 'connection_failed'
  if (kind && ['upstream_error', 'server_error', 'tool_error'].includes(kind)) return 'upstream_error'
  return 'unknown'
}

function rankTools(records: ToolCallRecord[]): ToolUsageEntry[] {
  const map = new Map<string, ToolUsageEntry>()
  for (const record of records) {
    const entry = map.get(record.tool) ?? { name: record.tool, calls: 0, failed: 0 }
    entry.calls += 1
    if (record.outcome === 'failed') entry.failed += 1
    map.set(record.tool, entry)
  }
  return [...map.values()].sort((a, b) => b.calls - a.calls)
}

function rankAgents(records: ToolCallRecord[]): AgentUsageEntry[] {
  const map = new Map<string, AgentUsageEntry>()
  for (const record of records) {
    const entry = map.get(record.agent_id) ?? {
      id: record.agent_id,
      label: record.agent_label,
      kind: record.agent_kind,
      calls: 0,
    }
    entry.calls += 1
    map.set(record.agent_id, entry)
  }
  return [...map.values()].sort((a, b) => b.calls - a.calls)
}

function rankActorBy(
  records: ToolCallRecord[],
  keyOf: (r: ToolCallRecord) => string,
  labelOf: (r: ToolCallRecord) => string,
  kind: ActorKind,
): ActorUsageEntry[] {
  const map = new Map<string, ActorUsageEntry>()
  for (const record of records) {
    const id = keyOf(record)
    const entry = map.get(id) ?? { id, label: labelOf(record), kind, calls: 0 }
    entry.calls += 1
    map.set(id, entry)
  }
  return [...map.values()].sort((a, b) => b.calls - a.calls)
}

function toFacet(entries: ActorUsageEntry[]): ActorFacet {
  return { active: entries.length, top: entries.slice(0, 8) }
}

/** Nearest-rank percentile over an already-sorted ascending array. */
function percentile(sorted: number[], p: number): number {
  if (sorted.length === 0) return 0
  const idx = Math.min(sorted.length - 1, Math.floor((p / 100) * sorted.length))
  return sorted[idx]
}

/** Nearest-rank median, the rule the gateway uses for p50_elapsed_ms. */
function median(samples: number[]): number {
  return [...samples].sort((a, b) => a - b)[Math.ceil(samples.length / 2) - 1]
}

function groupSum<K>(
  records: ToolCallRecord[],
  keyOf: (r: ToolCallRecord) => K,
  valueOf: (r: ToolCallRecord) => number,
): Map<K, number> {
  const map = new Map<K, number>()
  for (const record of records) {
    const key = keyOf(record)
    map.set(key, (map.get(key) ?? 0) + valueOf(record))
  }
  return map
}

function sumTokens(records: ToolCallRecord[]): { input: number; output: number } {
  return records.reduce(
    (acc, r) => ({ input: acc.input + r.input_tokens, output: acc.output + r.output_tokens }),
    { input: 0, output: 0 },
  )
}

function recentCalls(records: ToolCallRecord[], limit = 25): ToolCallRecord[] {
  return [...records].sort((a, b) => b.ts - a.ts).slice(0, limit)
}

function aggregateDashboard(
  stream: ToolCallRecord[],
  window: MetricsWindow,
  now: number,
): DashboardMetrics {
  const tools = rankTools(stream)
  const tokens = sumTokens(stream)
  const total = stream.length
  const failedRecords = stream.filter((r) => r.outcome === 'failed')
  const failed = failedRecords.length
  const totalTokens = tokens.input + tokens.output

  const agentEntries = rankActorBy(
    stream.filter((r) => r.agent_kind === 'agent'),
    (r) => r.agent_id,
    (r) => r.agent_label,
    'agent',
  )
  const deviceEntries = rankActorBy(
    stream.filter((r) => r.agent_kind === 'device'),
    (r) => r.agent_id,
    (r) => r.agent_label,
    'device',
  )

  const codeRecords = stream.filter((r) => r.tool === 'code_execute')
  const codeRuns = codeRecords.length
  const fanTotal = Math.round(codeRuns * 3.4)
  const codeTimeouts = codeRecords.filter((r) => r.error_kind === 'timeout').length

  // Latency percentiles + slowest tools.
  const latencies = stream.map((r) => r.elapsed_ms).sort((a, b) => a - b)
  const avgLatency = latencies.length
    ? Math.round(latencies.reduce((s, v) => s + v, 0) / latencies.length)
    : 0
  const latencyByTool = new Map<string, { sum: number; n: number }>()
  for (const r of stream) {
    const e = latencyByTool.get(r.tool) ?? { sum: 0, n: 0 }
    e.sum += r.elapsed_ms
    e.n += 1
    latencyByTool.set(r.tool, e)
  }
  const slowest = [...latencyByTool.entries()]
    .map(([name, { sum, n }]) => ({ name, avg_ms: Math.round(sum / n) }))
    .sort((a, b) => b.avg_ms - a.avg_ms)
    .slice(0, 3)

  // Failures by kind.
  const byKind = [...groupSum(failedRecords, (r) => r.error_kind ?? 'unknown', () => 1).entries()]
    .map(([kind, count]) => ({ kind, count }))
    .sort((a, b) => b.count - a.count)

  // Surfaces.
  const surfaces = [...groupSum(stream, (r) => r.surface, () => 1).entries()]
    .map(([surface, calls]) => ({ surface, calls }))
    .sort((a, b) => b.calls - a.calls)

  // Tokens by tool.
  const tokensByTool = [...groupSum(stream, (r) => r.tool, (r) => r.input_tokens + r.output_tokens).entries()]
    .map(([name, t]) => ({ name, tokens: t }))
    .sort((a, b) => b.tokens - a.tokens)
    .slice(0, 5)

  // Upstreams.
  const upstreamMap = new Map<string, { calls: number; failed: number; elapsed: number; samples: number[] }>()
  for (const r of stream) {
    const name = TOOL_UPSTREAM[r.tool] ?? r.tool
    const e = upstreamMap.get(name) ?? { calls: 0, failed: 0, elapsed: 0, samples: [] }
    e.calls += 1
    e.elapsed += r.elapsed_ms
    e.samples.push(r.elapsed_ms)
    if (r.outcome === 'failed') e.failed += 1
    upstreamMap.set(name, e)
  }
  const upstreams = [...upstreamMap.entries()]
    .map(([name, v]) => ({ name, calls: v.calls, failed: v.failed, avgMs: Math.round(v.elapsed / v.calls), p50Ms: median(v.samples) }))
    .sort((a, b) => b.calls - a.calls)

  // Throughput + hourly rhythm.
  const minuteBuckets = groupSum(stream, (r) => Math.floor(r.ts / 60_000), () => 1)
  const peakPerMin = minuteBuckets.size ? Math.max(...minuteBuckets.values()) : 0
  const windowMinutes = WINDOW_MS[window] / 60_000
  const hourly = Array.from({ length: 24 }, (_, hour) => ({ hour, calls: 0 }))
  for (const r of stream) hourly[new Date(r.ts).getHours()].calls += 1
  let busiestHour = 0
  for (let h = 1; h < 24; h += 1) {
    if (hourly[h].calls > hourly[busiestHour].calls) busiestHour = h
  }

  // New vs returning agents (mocked split — deterministic).
  const distinctAgents = agentEntries.length + deviceEntries.length
  const newAgents = Math.min(distinctAgents, Math.max(1, Math.round(distinctAgents * 0.3)))

  return {
    window,
    since_ms: now - WINDOW_MS[window],
    until_ms: now,
    collected: {
      tokens: true,
      surfaces: true,
      fan_out: true,
      actor_kinds: true,
      complete_window_analytics: true,
    },
    tool_calls: { total, failed, succeeded: total - failed },
    tools: { top: tools.slice(0, 5), least: tools.slice(-3).reverse(), distinct: tools.length },
    tokens: {
      input: tokens.input,
      output: tokens.output,
      total: totalTokens,
      avg_per_call: total > 0 ? Math.round(totalTokens / total) : 0,
    },
    actors: {
      agent: toFacet(agentEntries),
      device: toFacet(deviceEntries),
      ip: toFacet(rankActorBy(stream, (r) => r.ip, (r) => r.ip, 'ip')),
    },
    fan_out: {
      runs: codeRuns,
      total_calls: fanTotal,
      avg_calls_per_run: codeRuns > 0 ? Math.round((fanTotal / codeRuns) * 10) / 10 : 0,
      max_calls_in_run: Math.min(8, 4 + Math.round(WINDOW_SCALE[window] / 20)),
      timeout_rate: codeRuns > 0 ? Math.round((codeTimeouts / codeRuns) * 100) / 100 : 0,
      truncation_rate: codeRuns > 0 ? Math.round(0.18 * 100) / 100 : 0,
      artifact_writes: Math.round(codeRuns * 0.3),
    },
    latency: {
      p50: percentile(latencies, 50),
      p95: percentile(latencies, 95),
      p99: percentile(latencies, 99),
      avg: avgLatency,
      slowest,
    },
    errors: { total: failed, by_kind: byKind },
    surfaces,
    tokens_by_tool: tokensByTool,
    upstreams,
    throughput: {
      peak_per_min: peakPerMin,
      avg_per_min: Math.round((total / windowMinutes) * 100) / 100,
      busiest_hour: busiestHour,
    },
    hourly,
    agents_seen: { new: newAgents, returning: distinctAgents - newAgents },
    timeseries: bucketize(stream, window, now),
  }
}

// ── Real path (mirrors logs-client) ────────────────────────────────────────

function metricsActionUrl(baseUrl?: string) {
  return `${normalizeGatewayApiBase(baseUrl)}/gateway`
}

async function parseJsonResponse<T>(response: Response): Promise<T> {
  const raw = await response.text()
  if (raw.length === 0) {
    throw new MetricsApiError(
      `request failed with status ${response.status} ${response.statusText}`.trim(),
      response.status,
    )
  }
  let payload: unknown
  try {
    payload = JSON.parse(raw)
  } catch (error) {
    throw new Error(`invalid JSON response from gateway: ${response.status}`, { cause: error })
  }
  if (!response.ok) {
    const message =
      typeof (payload as { message?: unknown })?.message === 'string'
        ? (payload as { message: string }).message
        : `request failed with status ${response.status}`
    const code = typeof (payload as { kind?: unknown })?.kind === 'string'
      ? (payload as { kind: string }).kind
      : undefined
    throw new MetricsApiError(message, response.status, code)
  }
  return payload as T
}

async function postGatewayUsageAction<T>(
  action: string,
  params: object,
  options?: MetricsRequestOptions,
): Promise<T> {
  const generation = getBrowserSessionEpoch()
  const authority = getSessionAuthority()
    ? captureGatewayAuthority(options?.signal)
    : undefined
  try {
    return await withRequestTiming(`metrics.${action}`, async () => {
      const response = await fetch(
        metricsActionUrl(options?.baseUrl),
        gatewayRequestInit(
          action,
          params,
          options?.token,
          authority?.signal ?? options?.signal,
          options?.standaloneBearerAuth,
        ),
      )
      const payload = await parseJsonResponse<T>(response)
      assertGatewayAuthorityCurrent(authority?.generation ?? generation)
      return payload
    })
  } finally {
    authority?.finish()
  }
}

function usageTimeBounds(window: MetricsWindow, now: number, query?: ToolCallQuery) {
  return {
    since_unix: Math.floor((query?.since_ms ?? (now - WINDOW_MS[window])) / 1000),
    until_unix: Math.floor((query?.until_ms ?? now) / 1000),
  }
}

function usageFilterParams(window: MetricsWindow, now: number, query?: ToolCallQuery) {
  return {
    ...usageTimeBounds(window, now, query),
    upstream: query?.upstream,
    tool: query?.tool,
    capability: query?.capability,
    operation: query?.operation,
    subject_scoped: query?.subject_scoped,
    actor: query?.agent,
    client_name: query?.client_name,
    client_version: query?.client_version,
    agent_id: query?.agent_id,
    outcome: query?.error_kind ?? query?.outcome,
    search: query?.search?.trim() || undefined,
  }
}

const ATTRIBUTION_FILTER_KEYS = ['client_name', 'client_version', 'agent_id'] as const

function requestedAttributionFilters(query?: ToolCallQuery): UsageAttributionFilters | undefined {
  const filters = {
    client_name: query?.client_name,
    client_version: query?.client_version,
    agent_id: query?.agent_id,
  }
  return ATTRIBUTION_FILTER_KEYS.some((key) => filters[key] !== undefined) ? filters : undefined
}

function assertAttributionFiltersApplied(
  response: { attribution_filters?: UsageAttributionFilters },
  expected: UsageAttributionFilters | undefined,
) {
  if (!expected) return
  const matches = ATTRIBUTION_FILTER_KEYS.every(
    (key) => response.attribution_filters?.[key] === expected[key],
  )
  if (!matches) {
    throw new MetricsApiError(
      'This gateway does not support precise client and agent usage filters. Upgrade it before opening this identity drill-down.',
      409,
      'usage_attribution_filters_unsupported',
    )
  }
}

function usageMetricsParams(
  window: MetricsWindow,
  now: number,
  query?: ToolCallQuery,
  options?: { buckets?: boolean; facets?: boolean },
) {
  return {
    ...usageFilterParams(window, now, query),
    bucket_count: options?.buckets ? WINDOW_BUCKETS[window] : 0,
    timezone: Intl.DateTimeFormat().resolvedOptions().timeZone || undefined,
    timezone_offset_minutes: -new Date(now).getTimezoneOffset(),
    include_facets: options?.facets ?? false,
  }
}

async function fetchPersistedCalls(
  window: MetricsWindow,
  options?: MetricsRequestOptions,
  query?: ToolCallQuery,
  limit = 50,
  now = Date.now(),
): Promise<GatewayUsageCalls> {
  return postGatewayUsageAction<GatewayUsageCalls>(
    'gateway.usage.calls',
    {
      ...usageFilterParams(window, now, query),
      limit,
      cursor: query?.cursor,
      include_total: true,
    },
    options,
  )
}

function persistedCallRecords(rows: GatewayUsageCalls): ToolCallRecord[] {
  return rows.calls.map((call, index) => ({
    id: `${call.ts_unix}:${index}:${call.upstream}:${call.tool}`,
    ts: call.ts_unix * 1000,
    tool: `${call.upstream}::${call.tool}`,
    action: call.operation ?? null,
    capability: call.capability,
    agent_id: call.actor,
    agent_label: usageActorLabel(call.actor, call.attribution),
    agent_kind: usageActorKind(call.attribution),
    ip: '',
    surface: call.surface ?? 'unknown',
    outcome: call.outcome === 'ok' ? 'ok' : 'failed',
    error_kind: call.outcome === 'ok' ? null : call.outcome,
    input_tokens: 0,
    output_tokens: 0,
    elapsed_ms: call.elapsed_ms,
    response_bytes: call.response_bytes ?? null,
    subject_scoped: call.subject_scoped ?? false,
  }))
}

function summaryTimeseries(summary: GatewayUsageMetrics): MetricsBucket[] {
  return summary.timeseries.map((bucket) => ({
    ts: bucket.ts_unix * 1000,
    calls: bucket.calls,
    failed: bucket.failed,
    ...(bucket.outcomes ? {
      outcomes: bucket.outcomes.map((outcome) => ({ kind: outcome.kind, count: outcome.calls })),
    } : {}),
  }))
}

function summaryTools(summary: GatewayUsageMetrics): ToolUsageEntry[] {
  return summary.top_tools.map((tool) => ({
    name: `${tool.upstream}::${tool.tool}`,
    calls: tool.calls,
    failed: tool.failed,
  }))
}

// ── Public fetchers ────────────────────────────────────────────────────────

/** An indexed insertion-order marker, without a COUNT or retained-log scan.
 * Polling this internal gateway action does not produce an upstream usage row. */
/** Mock `gateway.clients.list`: one row per mock agent and network origin. */
function mockConnectedClients(now: number): ConnectedClient[] {
  return MOCK_AGENTS.filter((agent) => agent.kind === 'agent').flatMap((agent) =>
    agent.ips.map((ip, index) => ({
      subject: `sub:${agent.id}`,
      authorized_client_id: null,
      client_name: agent.label,
      client_version: '1.0.0',
      transport: 'http',
      connected_at: new Date(now - (index + 1) * 3_600_000).toISOString(),
      last_seen_at: new Date(now - index * 60_000).toISOString(),
      observation_count: agent.weight,
      network_origin: ip,
      user_agent: `${agent.id}/1.0`,
    })),
  )
}

/** Clients observed by the gateway's own MCP endpoint (admin-only). */
export async function fetchConnectedClients(signal?: AbortSignal): Promise<ConnectedClient[]> {
  if (USE_MOCK_DATA) return mockConnectedClients(Date.now())
  return postGatewayUsageAction<ConnectedClient[]>('gateway.clients.list', {}, { signal })
}

export type ActivityTimeline = {
  /** 24 hourly buckets, oldest first. */
  buckets: Array<{ ts: number; calls: number }>
  /** Hourly calls for the busiest servers (at most four), aligned with `buckets`. */
  servers: Record<string, number[]>
  total: number
}

export type UsageSlice = {
  upstreams: Array<{ name: string; calls: number; avgMs?: number; p50Ms?: number }>
  clients: Array<{ name: string; calls: number }>
  /** Calls, failures, latency and most-called tools over the whole slice (the Activity hour inspector). */
  total?: number
  failed?: number
  p50Ms?: number
  p95Ms?: number
  top?: Array<{ tool: string; calls: number }>
}

/** Calls per hour over the last 24 hours, with the busiest servers' own series. */
export async function fetchActivityTimeline(signal?: AbortSignal, now = Date.now()): Promise<ActivityTimeline> {
  if (USE_MOCK_DATA) {
    const start = now - WINDOW_MS['24h']
    const buckets = Array.from({ length: 24 }, (_, index) => ({ ts: start + index * 3_600_000, calls: 0 }))
    const perServer = new Map<string, number[]>()
    for (const record of buildCallStream('24h', now)) {
      const index = Math.min(23, Math.max(0, Math.floor((record.ts - start) / 3_600_000)))
      buckets[index].calls += 1
      const name = TOOL_UPSTREAM[record.tool] ?? record.tool
      const series = perServer.get(name) ?? Array(24).fill(0)
      series[index] += 1
      perServer.set(name, series)
    }
    const top = [...perServer.entries()].sort((a, b) => b[1].reduce((x, y) => x + y, 0) - a[1].reduce((x, y) => x + y, 0)).slice(0, 4)
    return { buckets, servers: Object.fromEntries(top), total: buckets.reduce((sum, bucket) => sum + bucket.calls, 0) }
  }
  const result = await fetchServerVolumeMetrics('24h', { signal })
  const buckets = result.timeseries.map((bucket) => ({ ts: bucket.ts_unix * 1000, calls: bucket.calls }))
  const servers = Object.fromEntries(Object.entries(result.upstream_timeseries ?? {}).map(([name, series]) => [name, series.map((bucket) => bucket.calls)]))
  return { buckets, servers, total: result.window_total_calls ?? buckets.reduce((sum, bucket) => sum + bucket.calls, 0) }
}

/** Calls by server and by client inside one time slice, for scrubbing the Activity map. */
export async function fetchUsageSlice(sinceMs: number, untilMs: number, signal?: AbortSignal): Promise<UsageSlice> {
  if (USE_MOCK_DATA) {
    const upstreams = new Map<string, { calls: number; elapsed: number; samples: number[] }>()
    const clients = new Map<string, number>()
    const tools = new Map<string, number>()
    const elapsed: number[] = []
    let failed = 0
    for (const record of buildCallStream('24h', untilMs)) {
      if (record.ts < sinceMs || record.ts >= untilMs) continue
      elapsed.push(record.elapsed_ms)
      if (record.outcome === 'failed') failed += 1
      tools.set(record.tool, (tools.get(record.tool) ?? 0) + 1)
      const name = TOOL_UPSTREAM[record.tool] ?? record.tool
      const row = upstreams.get(name) ?? { calls: 0, elapsed: 0, samples: [] }
      row.calls += 1
      row.elapsed += record.elapsed_ms
      row.samples.push(record.elapsed_ms)
      upstreams.set(name, row)
      if (record.agent_kind === 'agent') clients.set(record.agent_label, (clients.get(record.agent_label) ?? 0) + 1)
    }
    return {
      upstreams: [...upstreams.entries()].map(([name, row]) => ({ name, calls: row.calls, avgMs: Math.round(row.elapsed / row.calls), p50Ms: median(row.samples) })),
      clients: [...clients.entries()].map(([name, calls]) => ({ name, calls })),
      total: elapsed.length,
      failed,
      p50Ms: percentile(elapsed.sort((a, b) => a - b), 50),
      p95Ms: percentile(elapsed, 95),
      top: [...tools].sort((a, b) => b[1] - a[1]).slice(0, 3).map(([tool, calls]) => ({ tool, calls })),
    }
  }
  const result = await postGatewayUsageAction<GatewayUsageMetrics>(
    'gateway.usage.metrics',
    { since_unix: Math.floor(sinceMs / 1000), until_unix: Math.floor(untilMs / 1000), include_client_edges: true },
    { signal },
  )
  const clients = new Map<string, number>()
  for (const edge of result.client_edges ?? []) {
    const name = edge.client_name ?? edge.agent_id ?? 'Unknown client'
    clients.set(name, (clients.get(name) ?? 0) + edge.calls)
  }
  return {
    upstreams: result.upstreams.map((row) => ({ name: row.upstream, calls: row.calls, ...(typeof row.avg_elapsed_ms === 'number' ? { avgMs: Math.round(row.avg_elapsed_ms) } : {}), ...(typeof row.p50_elapsed_ms === 'number' ? { p50Ms: row.p50_elapsed_ms } : {}) })),
    clients: [...clients.entries()].map(([name, calls]) => ({ name, calls })),
    total: result.total_calls,
    failed: result.error_calls,
    p50Ms: result.p50_elapsed_ms,
    p95Ms: result.p95_elapsed_ms,
    top: result.top_tools.slice(0, 3).map((tool) => ({ tool: `${tool.upstream}::${tool.tool}`, calls: tool.calls })),
  }
}

/** Mock client edges derived from the mock call stream, keyed like the mock clients. */
function mockClientEdges(window: MetricsWindow, now: number): ClientEdge[] {
  const agents = new Map(MOCK_AGENTS.map((agent) => [agent.id, agent]))
  const edges = new Map<string, ClientEdge & { elapsed: number }>()
  for (const record of buildCallStream(window, now)) {
    const agent = agents.get(record.agent_id)
    if (!agent || agent.kind !== 'agent') continue
    const upstream = TOOL_UPSTREAM[record.tool] ?? record.tool
    const key = `${agent.id}|${record.ip}|${upstream}`
    const edge = edges.get(key) ?? {
      inboundActor: `sub:${agent.id}`,
      clientName: agent.label,
      clientVersion: '1.0.0',
      networkOrigin: record.ip,
      upstream,
      calls: 0,
      failed: 0,
      avgMs: 0,
      elapsed: 0,
    }
    edge.calls += 1
    edge.elapsed += record.elapsed_ms
    if (record.outcome === 'failed') edge.failed += 1
    edges.set(key, edge)
  }
  return [...edges.values()]
    .map(({ elapsed, ...edge }) => ({ ...edge, avgMs: Math.round(elapsed / edge.calls) }))
    .sort((a, b) => b.calls - a.calls)
}

/** Calls grouped by client identity, network origin and upstream (busiest first, at most 500). */
export async function fetchClientEdges(window: MetricsWindow, signal?: AbortSignal, now = Date.now()): Promise<{ edges: ClientEdge[]; truncated: boolean }> {
  if (USE_MOCK_DATA) return { edges: mockClientEdges(window, now), truncated: false }
  const bounds = usageTimeBounds(window, now)
  const result = await postGatewayUsageAction<GatewayUsageMetrics>(
    'gateway.usage.metrics',
    { since_unix: bounds.since_unix, until_unix: bounds.until_unix, include_client_edges: true },
    { signal },
  )
  const optional = (value: string | null | undefined) => value ?? undefined
  return {
    edges: (result.client_edges ?? []).map((edge) => ({
      inboundActor: optional(edge.inbound_actor),
      clientName: optional(edge.client_name),
      clientVersion: optional(edge.client_version),
      authorizedClientId: optional(edge.authorized_client_id),
      networkOrigin: optional(edge.network_origin),
      agentId: optional(edge.agent_id),
      upstream: edge.upstream,
      calls: edge.calls,
      failed: edge.failed,
      avgMs: Math.round(edge.avg_elapsed_ms),
    })),
    truncated: Boolean(result.client_edges_truncated),
  }
}

export async function fetchDashboardChangeToken(
  options?: MetricsRequestOptions,
): Promise<DashboardChangeToken> {
  if (USE_MOCK_DATA) {
    options?.signal?.throwIfAborted?.()
    const latest = buildCallStream('1h', Date.now()).at(-1)
    return { latestCallId: latest ? Number(latest.id.split('-').at(-1)) : null, tsUnix: latest ? Math.floor(latest.ts / 1000) : null }
  }
  const response = await postGatewayUsageAction<GatewayUsageCalls>(
    'gateway.usage.calls',
    { limit: 1, include_total: false },
    options,
  )
  const latest = response.calls[0]
  const marker = response.latest_ingested_call_id
  if (marker === undefined || (marker !== null && (!Number.isSafeInteger(marker) || marker <= 0))) {
    throw new MetricsApiError('This gateway does not expose an ingestion-order usage marker for change detection.', 409, 'usage_change_token_unsupported')
  }
  return { latestCallId: marker, tsUnix: latest?.ts_unix ?? null }
}

export async function fetchDashboardMetrics(
  window: MetricsWindow,
  options?: MetricsRequestOptions,
  logMode?: DashboardLogMode | Promise<DashboardLogMode>,
): Promise<DashboardMetrics> {
  if (USE_MOCK_DATA) {
    options?.signal?.throwIfAborted?.()
    const now = Date.now()
    return aggregateDashboard(buildCallStream(window, now), window, now)
  }
  const now = Date.now()
  const standalone = options?.standaloneBearerAuth === true
  let observabilityError: string | undefined = standalone ? 'retained logs are unavailable in standalone bearer mode' : undefined
  const [summaryResult, logsResult, modeResult] = await Promise.allSettled([
    postGatewayUsageAction<GatewayUsageMetrics>(
      'gateway.usage.metrics',
      usageMetricsParams(window, now, undefined, { buckets: true }),
      options,
    ),
    logMode !== undefined || standalone ? Promise.resolve(null) : queryServerLogs(
      { limit: 500, max_scan_bytes: 2 * 1024 * 1024, stop_after_limit: true },
      { baseUrl: options?.baseUrl, signal: options?.signal },
    ).catch((error: unknown) => {
      if (options?.signal?.aborted) throw error
      observabilityError = error instanceof Error ? error.message : 'server log query failed'
      return null
    }),
    logMode,
  ])
  // Retain request ownership until both parallel operations settle. A failed
  // aggregate must not release the hook's flight while its log scan is active.
  options?.signal?.throwIfAborted()
  if (modeResult.status === 'rejected') throw modeResult.reason
  if (summaryResult.status === 'rejected') throw summaryResult.reason
  if (logsResult.status === 'rejected') throw logsResult.reason
  const summary = summaryResult.value
  const logResult = logsResult.value
  const resolvedLogMode = modeResult.value
  const metrics = aggregateGatewayUsage(window, now, summary)
  const observation = standalone ? null : resolvedLogMode?.logs ?? (logResult ? {
    observedAt: Date.now(), entries: logResult.entries, truncated: logResult.truncated,
  } : null)
  if (observation) {
    const enriched = enrichDashboardWithObservability(metrics, observation.entries, window, now)
    return {
      ...enriched,
      sampleProvenance: `Retained observability dimensions are a bounded sample of up to 500 rows/2 MiB observed at ${new Date(observation.observedAt).toISOString()}${observation.truncated ? ' (truncated)' : ''}; token, surface, and Code Mode counts are not complete-window totals.`,
    }
  }
  return {
    ...metrics,
    warnings: [
      ...(metrics.warnings ?? []),
      `Retained observability is unavailable: ${resolvedLogMode?.error ?? observabilityError ?? 'server logs were skipped'}. Token, surface, and Code Mode fan-out dimensions are not available for this view.`,
    ],
  }
}

export async function fetchToolDetail(
  name: string,
  window: MetricsWindow,
  options?: MetricsRequestOptions,
): Promise<ToolDetail> {
  if (USE_MOCK_DATA) {
    options?.signal?.throwIfAborted?.()
    const now = Date.now()
    const records = buildCallStream(window, now).filter((r) => r.tool === name)
    const tokens = sumTokens(records)
    const calls = records.length
    const totalTokens = tokens.input + tokens.output
    return {
      name,
      window,
      calls,
      failed: records.filter((r) => r.outcome === 'failed').length,
      total_tokens: totalTokens,
      avg_tokens: calls > 0 ? Math.round(totalTokens / calls) : 0,
      avg_elapsed_ms:
        calls > 0 ? Math.round(records.reduce((s, r) => s + r.elapsed_ms, 0) / calls) : 0,
      tokens_collected: true,
      timeseries: bucketize(records, window, now),
      top_callers: rankAgents(records).slice(0, 5),
      recent: recentCalls(records),
    }
  }
  const now = Date.now()
  const query: ToolCallQuery = { window, tool: name }
  const [summary, rows] = await Promise.all([
    postGatewayUsageAction<GatewayUsageMetrics>(
      'gateway.usage.metrics',
      usageMetricsParams(window, now, query, { buckets: true }),
      options,
    ),
    fetchPersistedCalls(window, options, query, 25, now),
  ])
  return {
    name,
    window,
    calls: summary.total_calls,
    failed: summary.error_calls,
    total_tokens: 0,
    avg_tokens: 0,
    avg_elapsed_ms: Math.round(summary.avg_elapsed_ms),
    tokens_collected: false,
    timeseries: summaryTimeseries(summary),
    top_callers: summary.top_actors.slice(0, 5).map(usageActorEntry),
    recent: recentCalls(persistedCallRecords(rows)),
  }
}

export async function fetchAgentDetail(
  target: ActorDrillTarget,
  window: MetricsWindow,
  options?: MetricsRequestOptions,
): Promise<AgentDetail> {
  if (USE_MOCK_DATA) {
    options?.signal?.throwIfAborted?.()
    const id = target.filter.actor
    const now = Date.now()
    const records = buildCallStream(window, now).filter((r) => r.agent_id === id)
    const tokens = sumTokens(records)
    const first = records[0]
    return {
      id,
      filter: target.filter,
      label: first?.agent_label ?? id,
      kind: first?.agent_kind ?? 'agent',
      window,
      calls: records.length,
      failed: records.filter((r) => r.outcome === 'failed').length,
      total_tokens: tokens.input + tokens.output,
      tokens_collected: true,
      tools_used: rankTools(records),
      timeseries: bucketize(records, window, now),
      recent: recentCalls(records),
    }
  }
  if (target.kind === 'client' && (!target.filter.client_name || !target.filter.client_version)) {
    throw new MetricsApiError(
      'This client record does not include the exact initialized name and version needed for a precise drill-down.',
      422,
      'usage_client_identity_incomplete',
    )
  }
  if (target.kind === 'agent' && !target.filter.agent_id) {
    throw new MetricsApiError(
      'This Agent record does not include the trusted Agent ID needed for a precise drill-down.',
      422,
      'usage_agent_identity_incomplete',
    )
  }
  const now = Date.now()
  const query: ToolCallQuery = {
    window,
    agent: target.filter.actor,
    client_name: target.filter.client_name,
    client_version: target.filter.client_version,
    agent_id: target.filter.agent_id,
  }
  const [summary, rows] = await Promise.all([
    postGatewayUsageAction<GatewayUsageMetrics>(
      'gateway.usage.metrics',
      usageMetricsParams(window, now, query, { buckets: true }),
      options,
    ),
    fetchPersistedCalls(window, options, query, 25, now),
  ])
  const expectedFilters = requestedAttributionFilters(query)
  assertAttributionFiltersApplied(summary, expectedFilters)
  assertAttributionFiltersApplied(rows, expectedFilters)
  return {
    id: target.filter.actor,
    filter: target.filter,
    label: target.label,
    kind: target.kind,
    window,
    calls: summary.total_calls,
    failed: summary.error_calls,
    total_tokens: 0,
    tokens_collected: false,
    tools_used: summaryTools(summary),
    timeseries: summaryTimeseries(summary),
    recent: recentCalls(persistedCallRecords(rows)),
  }
}

export async function fetchToolCalls(
  query: ToolCallQuery,
  options?: MetricsRequestOptions,
): Promise<ToolCallPage> {
  if (USE_MOCK_DATA) {
    options?.signal?.throwIfAborted?.()
    const now = Date.now()
    const since = query.since_ms ?? now - WINDOW_MS[query.window]
    const until = query.until_ms ?? now
    const stream = buildCallStream(query.window, now).filter((record) => record.ts >= since && record.ts <= until)
    const search = query.search?.trim().toLowerCase()
    const filtered = stream.filter((record) => {
      if (query.upstream && !record.tool.startsWith(`${query.upstream}::`)) return false
      if (query.tool && record.tool !== query.tool) return false
      if (query.capability && query.capability !== 'tools') return false
      if (query.operation && record.action !== query.operation) return false
      if (query.subject_scoped !== undefined && (record.subject_scoped ?? false) !== query.subject_scoped) return false
      if (query.agent && record.agent_id !== query.agent) return false
      if (query.ip && record.ip !== query.ip) return false
      if (query.error_kind && record.error_kind !== query.error_kind) return false
      if (query.outcome && record.outcome !== query.outcome) return false
      if (query.surface && record.surface !== query.surface) return false
      if (search) {
        const hay = `${record.tool} ${record.action ?? ''} ${record.agent_label} ${record.ip} ${record.error_kind ?? ''}`.toLowerCase()
        if (!hay.includes(search)) return false
      }
      return true
    }).sort((a, b) => b.ts - a.ts)
    const cursorOffset = query.cursor?.startsWith('mock:')
      ? Number.parseInt(query.cursor.slice(5), 10) || 0
      : query.offset ?? 0
    const limit = query.limit ?? 50
    const agentMap = new Map<string, string>()
    for (const record of stream) agentMap.set(record.agent_id, record.agent_label)
    const page = filtered.slice(cursorOffset, cursorOffset + limit)
    const elapsed = filtered.map((record) => record.elapsed_ms).sort((a, b) => a - b)
    const minuteCounts = new Map<number, number>()
    const hourCounts = new Map<number, number>()
    for (const record of filtered) {
      const minute = Math.floor(record.ts / 60_000)
      minuteCounts.set(minute, (minuteCounts.get(minute) ?? 0) + 1)
      const hour = new Date(record.ts).getHours()
      hourCounts.set(hour, (hourCounts.get(hour) ?? 0) + 1)
    }
    const busiestHour = [...hourCounts].reduce((best, entry) => entry[1] > best[1] ? entry : best, [0, 0])[0]
    return {
      calls: page,
      total: stream.length,
      filtered: filtered.length,
      next_cursor: cursorOffset + limit < filtered.length ? `mock:${cursorOffset + limit}` : null,
      analytics: {
        failed: filtered.filter((record) => record.outcome === 'failed').length,
        avg_elapsed_ms: filtered.length > 0 ? Math.round(elapsed.reduce((sum, value) => sum + value, 0) / filtered.length) : 0,
        p50_elapsed_ms: percentile(elapsed, 50),
        p95_elapsed_ms: percentile(elapsed, 95),
        p99_elapsed_ms: percentile(elapsed, 99),
        peak_per_min: Math.max(0, ...minuteCounts.values()),
        avg_per_min: filtered.length / Math.max(1, (until - since) / 60_000),
        busiest_hour: busiestHour,
        hourly: Array.from({ length: 24 }, (_, hour) => ({ hour, calls: hourCounts.get(hour) ?? 0 })),
      },
      facets: {
        upstreams: [...new Set(stream.map((record) => record.tool.split('::', 1)[0]))].sort(),
        tools: [...new Set(stream.map((record) => record.tool))].sort(),
        capabilities: ['tools'],
        operations: [...new Set(stream.map((record) => record.action).filter((value): value is string => Boolean(value)))].sort(),
        subject_scopes: [...new Set(stream.map((record) => record.subject_scoped ?? false))].sort(),
        agents: [...agentMap.entries()]
          .map(([actorId, label]) => ({ id: actorId, label }))
          .sort((a, b) => a.label.localeCompare(b.label) || a.id.localeCompare(b.id)),
        outcomes: [...new Set(stream.map((record) => record.error_kind ?? record.outcome))].sort(),
        ips: [...new Set(stream.map((record) => record.ip).filter(Boolean))].sort(),
        surfaces: [...new Set(stream.map((record) => record.surface))].sort(),
      },
      collected: { actors: true, ips: true, surfaces: true, tokens: true },
    }
  }

  const now = Date.now()
  const [summary, rows] = await Promise.all([
    postGatewayUsageAction<GatewayUsageMetrics>(
      'gateway.usage.metrics',
      usageMetricsParams(query.window, now, query, { facets: true }),
      options,
    ),
    fetchPersistedCalls(query.window, options, query, query.limit ?? 50, now),
  ])
  const expectedFilters = requestedAttributionFilters(query)
  assertAttributionFiltersApplied(summary, expectedFilters)
  assertAttributionFiltersApplied(rows, expectedFilters)
  const bounds = usageTimeBounds(query.window, now, query)
  const durationMinutes = Math.max(1, (bounds.until_unix - bounds.since_unix) / 60)
  return {
    calls: persistedCallRecords(rows),
    total: summary.window_total_calls,
    filtered: summary.total_calls,
    next_cursor: rows.next_cursor ?? null,
    analytics: {
      failed: summary.error_calls,
      avg_elapsed_ms: summary.avg_elapsed_ms,
      p50_elapsed_ms: summary.p50_elapsed_ms,
      p95_elapsed_ms: summary.p95_elapsed_ms,
      p99_elapsed_ms: summary.p99_elapsed_ms,
      peak_per_min: summary.peak_per_min,
      avg_per_min: summary.total_calls / durationMinutes,
      busiest_hour: summary.hourly.reduce((best, entry) => entry.calls > best.calls ? entry : best, { hour: 0, calls: 0 }).hour,
      hourly: summary.hourly.map((entry) => ({ hour: entry.hour, calls: entry.calls })),
    },
    facets: {
      upstreams: summary.facets.upstreams,
      tools: summary.facets.tools.map((target) => `${target.upstream}::${target.tool}`),
      capabilities: summary.facets.capabilities ?? [],
      operations: summary.facets.operations ?? [],
      subject_scopes: summary.facets.subject_scopes ?? [],
      agents: summary.facets.actors.map((actor) => ({ id: actor, label: actor })),
      outcomes: summary.facets.outcomes,
      ips: [],
      surfaces: [],
    },
    collected: { actors: true, ips: false, surfaces: false, tokens: false },
  }
}

/** Complete upstream summary, including timestamped buckets and tool rankings. */
export async function fetchGatewayUsageMetrics(
  window: MetricsWindow,
  upstream: string,
  now = Date.now(),
  options?: MetricsRequestOptions,
): Promise<GatewayUsageMetrics> {
  return postGatewayUsageAction<GatewayUsageMetrics>(
    'gateway.usage.metrics',
    usageMetricsParams(window, now, { window, upstream }, { buckets: true }),
    options,
  )
}

/** One server's last 24 hours, as the map inspector shows it. */
export type ServerUsage = { calls: number; p50Ms: number; p95Ms: number; top: Array<{ tool: string; calls: number }>; series: number[] }

const DAY_MS = 86_400_000

/** A server's calls, p50/p95, three most-called tools and hourly calls over 24 h. */
export async function fetchServerUsage(upstream: string, signal?: AbortSignal, now = Date.now()): Promise<ServerUsage> {
  if (USE_MOCK_DATA) {
    const records = buildCallStream('24h', now).filter((record) => (TOOL_UPSTREAM[record.tool] ?? record.tool) === upstream)
    const sorted = records.map((record) => record.elapsed_ms).sort((a, b) => a - b)
    const series = Array.from({ length: 24 }, () => 0)
    const tools = new Map<string, number>()
    for (const record of records) {
      series[Math.max(0, Math.min(23, Math.floor((record.ts - (now - DAY_MS)) / 3_600_000)))] += 1
      tools.set(record.tool, (tools.get(record.tool) ?? 0) + 1)
    }
    const top = [...tools].sort((a, b) => b[1] - a[1]).slice(0, 3).map(([tool, calls]) => ({ tool: tool.split('::').pop() ?? tool, calls }))
    return { calls: records.length, p50Ms: percentile(sorted, 50), p95Ms: percentile(sorted, 95), top, series }
  }
  const summary = await fetchGatewayUsageMetrics('24h', upstream, now, { signal })
  return {
    calls: summary.total_calls,
    p50Ms: summary.p50_elapsed_ms,
    p95Ms: summary.p95_elapsed_ms,
    top: summary.top_tools.filter((tool) => tool.upstream === upstream).slice(0, 3).map((tool) => ({ tool: tool.tool, calls: tool.calls })),
    series: summary.timeseries.map((bucket) => bucket.calls),
  }
}

/** One transactional total/top-four sample; old gateways must disclose lack of support. */
export async function fetchServerVolumeMetrics(window: MetricsWindow, options?: MetricsRequestOptions): Promise<GatewayUsageMetrics> {
  const result = await postGatewayUsageAction<GatewayUsageMetrics>(
    'gateway.usage.metrics',
    { ...usageMetricsParams(window, Date.now(), undefined, { buckets: true }), include_upstream_timeseries: true },
    options,
  )
  if (!result.upstream_timeseries) throw new MetricsApiError('This gateway does not support transactional server call history.', 409, 'server_volume_unsupported')
  return result
}

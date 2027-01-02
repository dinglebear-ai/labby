'use client'

import { useEffect, useMemo, useState } from 'react'
import { useRouter, useSearchParams } from 'next/navigation'
import Link from 'next/link'
import {
  Activity,
  ChevronLeft,
  ChevronRight,
  Clock,
  Download,
  Gauge,
  SlidersHorizontal,
  Users,
  Wrench,
  X,
} from 'lucide-react'
import { AppHeader } from '@/components/app-header'
import {
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from '@/components/ui/select'
import { Skeleton } from '@/components/ui/skeleton'
import { WindowSelector } from '@/components/dashboard/window-selector'
import { SurfaceTag } from '@/components/dashboard/recent-calls'
import { UsageCallCards } from '@/components/dashboard/usage-call-cards'
import { UsageCallDetail } from '@/components/dashboard/usage-call-detail'
import {
  OrbitBadge,
  OrbitButton,
  OrbitCellName,
  OrbitMeter,
  OrbitPageHead,
  OrbitTable,
  OrbitToolbar,
  type OrbitColumn,
} from '@/components/orbit/orbit-page'
import { useToolCalls } from '@/lib/hooks/use-usage-drilldown'
import { useDashboardMetrics } from '@/lib/hooks/use-dashboard-metrics'
import {
  WINDOW_LABELS,
  formatCompactNumber,
  formatDuration,
  formatRelativeTime,
} from '@/lib/dashboard/dashboard-metrics'
import { METRICS_WINDOWS, type CallOutcome, type MetricsWindow, type ToolCallRecord, type ToolUsageEntry } from '@/lib/types/metrics'
import { cn, getErrorMessage } from '@/lib/utils'
import { usageTraceHref } from '@/lib/observability/usage-trace-link'

const PAGE_SIZE = 50
const ALL = 'all'
const SEARCH_DEBOUNCE_MS = 300
const FILTER_TRIGGER = 'h-9 w-auto min-w-[140px] gap-[6px] rounded-[10px] border-aurora-border-strong bg-aurora-control-surface px-3 text-[13px] font-semibold shadow-none [&_svg]:size-[11px]'

function isWindow(value: string | null): value is MetricsWindow {
  return value !== null && (METRICS_WINDOWS as readonly string[]).includes(value)
}

function parseEpochMs(value: string | null): number | undefined {
  if (!value) return undefined
  const parsed = Number.parseInt(value, 10)
  return Number.isSafeInteger(parsed) && parsed > 0 ? parsed : undefined
}

function useDebouncedValue<T>(value: T, delayMs: number): T {
  const [debounced, setDebounced] = useState(value)

  useEffect(() => {
    const timer = window.setTimeout(() => setDebounced(value), delayMs)
    return () => window.clearTimeout(timer)
  }, [delayMs, value])

  return debounced
}

function formatBytes(value: number | null | undefined) {
  if (value === null || value === undefined) return '—'
  if (value < 1024) return `${value} B`
  if (value < 1024 * 1024) return `${(value / 1024).toFixed(1)} KB`
  return `${(value / (1024 * 1024)).toFixed(1)} MB`
}

function formatSliceTime(value: number) {
  return new Intl.DateTimeFormat(undefined, {
    month: 'short',
    day: 'numeric',
    hour: 'numeric',
    minute: '2-digit',
  }).format(value)
}

function callTarget(call: ToolCallRecord) {
  return [call.tool, call.action].filter(Boolean).join('.')
}

/** Usage targets are `upstream::tool`; the prototype shows them as Tool and Server. */
function splitTarget(name: string) {
  const separator = name.indexOf('::')
  return separator < 0 ? { server: '', tool: name } : { server: name.slice(0, separator), tool: name.slice(separator + 2) }
}

/**
 * The Activity sheet page from the Orbit prototype: a per-tool table for the
 * selected window (Tool, Server, Calls, latency, share), then the retained
 * call explorer with every filter, drill-down and the call inspector. Filters
 * and drill-downs stay in the URL so the view can be shared or reloaded.
 */
export function ActivityPage() {
  const params = useSearchParams()
  const router = useRouter()
  const initialWindow = isWindow(params.get('window')) ? (params.get('window') as MetricsWindow) : '24h'

  const focus = params.get('focus')
  const focusPercentile = params.get('percentile')
  const focusMetric = params.get('metric')
  const focusHour = params.get('hour')
  const [window, setWindow] = useState<MetricsWindow>(initialWindow)
  const [upstream, setUpstream] = useState<string>(params.get('upstream') ?? ALL)
  const [tool, setTool] = useState<string>(params.get('tool') ?? ALL)
  const [capability, setCapability] = useState<string>(params.get('capability') ?? ALL)
  const [operation, setOperation] = useState<string>(params.get('operation') ?? ALL)
  const [subjectScope, setSubjectScope] = useState<string>(params.get('subject') ?? ALL)
  const [agent, setAgent] = useState<string>(params.get('agent') ?? ALL)
  const [clientName, setClientName] = useState(params.get('client_name') ?? '')
  const [clientVersion, setClientVersion] = useState(params.get('client_version') ?? '')
  const [agentId, setAgentId] = useState(params.get('agent_id') ?? '')
  const [ip, setIp] = useState<string>(params.get('ip') ?? ALL)
  const [outcome, setOutcome] = useState<string>(params.get('outcome') ?? ALL)
  const [errorKind, setErrorKind] = useState<string>(params.get('error') ?? ALL)
  const [search, setSearch] = useState(params.get('search') ?? '')
  const [selectedCall, setSelectedCall] = useState<ToolCallRecord | null>(null)
  const [sinceMs, setSinceMs] = useState<number | undefined>(() => parseEpochMs(params.get('from')))
  const [untilMs, setUntilMs] = useState<number | undefined>(() => parseEpochMs(params.get('to')))
  const [cursorStack, setCursorStack] = useState<Array<string | null>>([null])
  const debouncedSearch = useDebouncedValue(search.trim(), SEARCH_DEBOUNCE_MS)
  const cursor = cursorStack[cursorStack.length - 1] ?? undefined
  const pageIndex = cursorStack.length - 1
  const resetPaging = () => setCursorStack([null])

  useEffect(() => {
    const next = new URLSearchParams()
    if (window !== '24h') next.set('window', window)
    if (upstream !== ALL) next.set('upstream', upstream)
    if (tool !== ALL) next.set('tool', tool)
    if (capability !== ALL) next.set('capability', capability)
    if (operation !== ALL) next.set('operation', operation)
    if (subjectScope !== ALL) next.set('subject', subjectScope)
    if (agent !== ALL) next.set('agent', agent)
    if (clientName) next.set('client_name', clientName)
    if (clientVersion) next.set('client_version', clientVersion)
    if (agentId) next.set('agent_id', agentId)
    if (ip !== ALL) next.set('ip', ip)
    if (outcome !== ALL) next.set('outcome', outcome)
    if (errorKind !== ALL) next.set('error', errorKind)
    if (debouncedSearch) next.set('search', debouncedSearch)
    if (sinceMs !== undefined) next.set('from', String(sinceMs))
    if (untilMs !== undefined) next.set('to', String(untilMs))
    if (focus) next.set('focus', focus)
    if (focusPercentile) next.set('percentile', focusPercentile)
    if (focusMetric) next.set('metric', focusMetric)
    if (focusHour) next.set('hour', focusHour)
    const query = next.toString()
    router.replace(query ? `/usage/?${query}` : '/usage/', { scroll: false })
  }, [agent, agentId, capability, clientName, clientVersion, debouncedSearch, errorKind, focus, focusHour, focusMetric, focusPercentile, ip, operation, outcome, router, sinceMs, subjectScope, tool, untilMs, upstream, window])

  const { data, isLoading, error, mutate } = useToolCalls({
    window,
    since_ms: sinceMs,
    until_ms: untilMs,
    upstream: upstream === ALL ? undefined : upstream,
    tool: tool === ALL ? undefined : tool,
    capability: capability === ALL ? undefined : capability,
    operation: operation === ALL ? undefined : operation,
    subject_scoped: subjectScope === ALL ? undefined : subjectScope === 'subject',
    agent: agent === ALL ? undefined : agent,
    client_name: clientName || undefined,
    client_version: clientVersion || undefined,
    agent_id: agentId || undefined,
    ip: ip === ALL ? undefined : ip,
    outcome: outcome === ALL ? undefined : (outcome as CallOutcome),
    error_kind: errorKind === ALL ? undefined : errorKind,
    search: debouncedSearch || undefined,
    limit: PAGE_SIZE,
    cursor,
  })
  const upstreamOptions = data?.facets.upstreams ?? []
  const toolOptions = data?.facets.tools ?? []
  const capabilityOptions = data?.facets.capabilities ?? []
  const operationOptions = data?.facets.operations ?? []
  const agentOptions = useMemo(
    () => (data?.facets.agents ?? []).map((entry) => [entry.id, entry.label] as const),
    [data],
  )
  const errorOptions = useMemo(
    () => (data?.facets.outcomes ?? []).filter((entry) => entry !== 'ok'),
    [data],
  )
  const ipOptions = data?.facets.ips ?? []
  const collected = data?.collected
  const showIps = collected?.ips ?? false
  const showSurfaces = collected?.surfaces ?? false
  const showTokens = collected?.tokens ?? false

  const filtered = data?.filtered ?? 0
  const showingFrom = filtered === 0 ? 0 : pageIndex * PAGE_SIZE + 1
  const showingTo = Math.min(pageIndex * PAGE_SIZE + (data?.calls.length ?? 0), filtered)
  const hasTimeSlice = sinceMs !== undefined || untilMs !== undefined
  const hasAttributionFilter = Boolean(clientName || clientVersion || agentId)
  const moreFilterCount = [
    tool !== ALL,
    capability !== ALL,
    operation !== ALL,
    subjectScope !== ALL,
    agent !== ALL,
    errorKind !== ALL,
    showIps && ip !== ALL,
  ].filter(Boolean).length

  const tableMeta = !data
    ? error ? 'Calls could not be read' : 'Loading…'
    : `${formatCompactNumber(filtered)} matching call${filtered === 1 ? '' : 's'}${
        data ? ` of ${formatCompactNumber(data.total)}` : ''
      }${filtered > 0 ? ` · ${showingFrom}–${showingTo}` : ''}`

  const focusMessage = data && focus ? (() => {
    if (focus === 'latency') {
      const percentile = focusPercentile === 'p50' || focusPercentile === 'p99' ? focusPercentile : 'p95'
      const value = percentile === 'p50'
        ? data.analytics.p50_elapsed_ms
        : percentile === 'p99'
          ? data.analytics.p99_elapsed_ms
          : data.analytics.p95_elapsed_ms
      return `${percentile === 'p50' ? 'Half' : percentile === 'p99' ? '99%' : '95%'} of ${formatCompactNumber(data.filtered)} calls were answered within ${formatDuration(value)}.`
    }
    if (focus === 'throughput') {
      if (focusMetric === 'peak') return `The busiest minute had ${formatCompactNumber(data.analytics.peak_per_min)} calls a minute.`
      if (focusMetric === 'average') return `On average there were ${data.analytics.avg_per_min.toFixed(2)} calls a minute.`
      const hour = data.analytics.busiest_hour
      return `The busiest hour starts at ${String(hour).padStart(2, '0')}:00.`
    }
    if (focus === 'hour') {
      const hour = Number.parseInt(focusHour ?? '', 10)
      const count = data.analytics.hourly.find((entry) => entry.hour === hour)?.calls ?? 0
      return Number.isInteger(hour) && hour >= 0 && hour < 24
        ? `${String(hour).padStart(2, '0')}:00 to the end of that hour had ${formatCompactNumber(count)} calls.`
        : 'Calls for each hour of the time you chose.'
    }
    if (focus === 'tokens') {
      return 'Labby does not record tokens for each call. The number of calls, failures, response times, people and servers are exact.'
    }
    return null
  })() : null

  const metrics = useDashboardMetrics(window)
  const toolRows = metrics.data?.tools.top ?? []
  const maxToolCalls = toolRows.reduce((max, row) => Math.max(max, row.calls), 0)
  const avgByTool = useMemo(() => {
    const byName = new Map<string, number>()
    for (const stat of metrics.data?.latency.slowest ?? []) {
      const name = stat.name.split(' · ')[0]
      if (!byName.has(name)) byName.set(name, stat.avg_ms)
    }
    return byName
  }, [metrics.data?.latency.slowest])

  const toolColumns: OrbitColumn<ToolUsageEntry>[] = [
    { id: 'tool', label: 'Tool', width: 'minmax(0, 2fr)', render: (row) => <OrbitCellName icon={<Wrench />} tone={row.failed > 0 ? 'warn' : 'accent'} mono>{splitTarget(row.name).tool}</OrbitCellName> },
    { id: 'server', label: 'Server', width: 'minmax(0, 1fr)', render: (row) => <span className="orbit-mono orbit-muted">{splitTarget(row.name).server || '—'}</span> },
    { id: 'calls', label: 'Calls', width: '.8fr', render: (row) => <>{formatCompactNumber(row.calls)}{row.failed > 0 ? <span className="orbit-muted" style={{ color: 'var(--aurora-error)' }}> · {formatCompactNumber(row.failed)} failed</span> : null}</> },
    // Per-tool percentiles are not collected; the slowest-tools aggregate carries an average for the slowest targets only.
    { id: 'avg', label: 'Avg', width: '.8fr', render: (row) => { const avg = avgByTool.get(row.name); return avg === undefined ? <span className="orbit-muted">—</span> : formatDuration(avg) } },
    // No per-tool series exists in the window aggregate: show its share of the busiest tool.
    { id: 'share', label: 'Share', width: '100px', render: (row) => <OrbitMeter value={row.calls} max={maxToolCalls} tone={row.failed > 0 ? 'warn' : 'accent'} /> },
  ]

  const exportPage = () => {
    if (!data && !metrics.data) return
    const payload = { window, tools: toolRows, calls: data?.calls ?? [], page: pageIndex + 1 }
    const blob = new Blob([JSON.stringify(payload, null, 2)], { type: 'application/json' })
    const href = URL.createObjectURL(blob)
    const anchor = document.createElement('a')
    anchor.href = href
    anchor.download = `labby-activity-${window}.json`
    anchor.click()
    URL.revokeObjectURL(href)
  }

  // The prototype aggregates per tool; the explorer API returns individual
  // retained calls, so each row is one call with its real target and outcome.
  const columns: OrbitColumn<ToolCallRecord>[] = [
    {
      id: 'target',
      label: 'Target · operation',
      width: 'minmax(0, 2fr)',
      render: (call) => (
        <OrbitCellName icon={<Wrench />} tone={call.outcome === 'failed' ? 'error' : 'accent'} mono>
          <Link href={usageTraceHref(call.tool)} aria-label={`View the steps of ${call.tool}`} title={callTarget(call)}>{call.tool}</Link>
          {call.action ? <span className="orbit-muted">.{call.action}</span> : null}
          {call.capability && call.capability !== 'tools' ? <span className="orbit-muted"> {call.capability}</span> : null}
        </OrbitCellName>
      ),
    },
    {
      id: 'scope',
      label: 'Permission',
      width: 'minmax(0, 1fr)',
      render: (call) => (
        <span title={call.subject_scoped ? "Connected with this person's own sign-in" : 'Connection shared by everyone'}>
          {call.subject_scoped ? 'Signed-in account' : 'Shared'}
          {showIps ? <span className="orbit-mono orbit-muted"> · {call.ip}</span> : null}
        </span>
      ),
    },
    ...(showSurfaces ? [{ id: 'surface', label: 'Came in through', width: '80px', render: (call: ToolCallRecord) => <SurfaceTag surface={call.surface} /> }] : []),
    {
      id: 'outcome',
      label: 'Outcome',
      width: '130px',
      render: (call) => call.outcome === 'failed'
        ? <OrbitBadge tone="error">{call.error_kind ?? 'failed'}</OrbitBadge>
        : <OrbitBadge tone="success">ok</OrbitBadge>,
    },
    ...(showTokens ? [{ id: 'tokens', label: 'Tokens', width: '80px', align: 'end' as const, render: (call: ToolCallRecord) => <span className="orbit-muted">{formatCompactNumber(call.input_tokens + call.output_tokens)}</span> }] : []),
    { id: 'response', label: 'Response', width: '84px', align: 'end', render: (call) => <span className="orbit-mono orbit-muted">{formatBytes(call.response_bytes)}</span> },
    { id: 'latency', label: 'Response time', width: '80px', align: 'end', render: (call) => formatDuration(call.elapsed_ms) },
    { id: 'when', label: 'When', width: '96px', align: 'end', render: (call) => <span className="orbit-muted">{formatRelativeTime(call.ts)}</span> },
  ]

  const tableEmpty = error && !data ? (
    <div role="alert">
      <span className="text-aurora-error">Couldn&apos;t load calls. </span>
      {getErrorMessage(error, 'Usage request failed')}{' '}
      <button type="button" onClick={() => mutate()} className="font-semibold text-aurora-accent-primary underline-offset-4 hover:underline">Retry</button>
    </div>
  ) : isLoading && !data ? (
    <div className="grid gap-3" aria-label="Loading calls">
      {Array.from({ length: 6 }, (_, i) => <Skeleton key={i} className="h-5 w-full" />)}
    </div>
  ) : 'No calls match these filters.'

  return (
    <>
      <AppHeader icon={<Activity className="size-3.5" />} breadcrumbs={[{ label: 'Activity' }]} />

      <div className="orbit-page" data-observe-page="activity">
        <OrbitPageHead
          eyebrow="Observe"
          title="Activity"
          sub="Calls, response times, tokens and results, by server, tool, caller, permission and IP address."
          actions={
            <>
              <WindowSelector
                value={window}
                onChange={(nextWindow) => {
                  setWindow(nextWindow)
                  setSinceMs(undefined)
                  setUntilMs(undefined)
                  resetPaging()
                }}
              />
              <OrbitButton icon={<Download />} title="Download this window's tool activity and the current page of calls as JSON" disabled={!data && !metrics.data} onClick={exportPage}>Export</OrbitButton>
            </>
          }
        />

        {focusMessage ? (
          <div className="orbit-banner observe-note" role="status">
            <Gauge size={16} strokeWidth={1.8} aria-hidden="true" />
            <span><b>Metric drill-down:</b> <span className="orbit-muted">{focusMessage}</span></span>
          </div>
        ) : null}

        {hasAttributionFilter ? (
          <div className="orbit-banner observe-note" role="status">
            <Users size={16} strokeWidth={1.8} aria-hidden="true" />
            <span className="min-w-0 truncate">
              <b>Only calls from:</b>{' '}
              <span className="orbit-muted">
                {agentId ? `Agent ${agentId}` : `App ${clientName}${clientVersion ? ` ${clientVersion}` : ''}`}
                {agent !== ALL ? ` · person ${agent}` : ''}
              </span>
            </span>
            <span style={{ marginLeft: 'auto' }}>
              <OrbitButton
                tone="ghost"
                icon={<X />}
                onClick={() => {
                  setAgent(ALL)
                  setClientName('')
                  setClientVersion('')
                  setAgentId('')
                  resetPaging()
                }}
              >
                Show everyone
              </OrbitButton>
            </span>
          </div>
        ) : null}

        {hasTimeSlice ? (
          <div className="orbit-banner observe-note" role="status">
            <Clock size={16} strokeWidth={1.8} aria-hidden="true" />
            <span>
              <b>Time slice:</b>{' '}
              <span className="orbit-muted">{sinceMs ? formatSliceTime(sinceMs) : 'window start'} → {untilMs ? formatSliceTime(untilMs) : 'now'}</span>
            </span>
            <span style={{ marginLeft: 'auto' }}>
              <OrbitButton tone="ghost" icon={<X />} onClick={() => { setSinceMs(undefined); setUntilMs(undefined); resetPaging() }}>Clear slice</OrbitButton>
            </span>
          </div>
        ) : null}

        <OrbitTable
          columns={toolColumns}
          rows={toolRows}
          rowKey={(row) => row.id ?? row.name}
          rowLabel={(row) => `Show calls to ${row.name}`}
          onOpen={(row) => { setTool(row.name); resetPaging() }}
          empty={metrics.error && !metrics.data ? 'Tool activity can’t be shown for this time.' : metrics.isLoading && !metrics.data ? 'Loading tool activity…' : 'No tool calls in this window.'}
          minWidth={600}
        />

        <div className="orbit-card-head" style={{ padding: 0 }}>
          <h2 className="orbit-card-title">Calls</h2>
          <span className="orbit-muted" style={{ fontSize: 12 }}>
            {tableMeta} · {WINDOW_LABELS[window]}
            {data ? ` · ${formatCompactNumber(data.analytics.failed)} failed · slowest 5% over ${formatDuration(data.analytics.p95_elapsed_ms)} · at most ${formatCompactNumber(data.analytics.peak_per_min)} a minute · ${data.facets.agents.length} ${data.facets.agents.length === 1 ? 'caller' : 'callers'}${showIps ? ` · ${data.facets.ips.length} IPs` : ''}` : ''}
          </span>
        </div>

        <div data-activity-filters="1">
          <OrbitToolbar
            search={search}
            onSearch={(value) => { setSearch(value); resetPaging() }}
            placeholder="Search calls"
            chips={[
              { id: ALL, label: 'All' },
              { id: 'ok', label: 'Succeeded' },
              { id: 'failed', label: 'Failed' },
            ]}
            active={outcome}
            onChip={(value) => { setOutcome(value); if (value !== 'failed') setErrorKind(ALL); resetPaging() }}
          >
            <Select value={upstream} onValueChange={(value) => { setUpstream(value); resetPaging() }}>
              <SelectTrigger aria-label="Server" className={FILTER_TRIGGER}><SelectValue placeholder="Server" /></SelectTrigger>
              <SelectContent><SelectItem value={ALL}>All servers</SelectItem>{upstreamOptions.map((name) => <SelectItem key={name} value={name}>{name}</SelectItem>)}</SelectContent>
            </Select>
            <details className="group relative">
              <summary
                aria-label={`More filters${moreFilterCount ? `, ${moreFilterCount} active` : ''}`}
                className={cn(
                  'orbit-btn orbit-btn-outline list-none focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-aurora-accent-primary [&::-webkit-details-marker]:hidden',
                  moreFilterCount ? 'text-aurora-accent-strong' : null,
                )}
              >
                <SlidersHorizontal aria-hidden="true" />
                More filters{moreFilterCount ? ` · ${moreFilterCount}` : ''}
              </summary>
              <div className="absolute right-0 z-30 mt-2 grid w-[min(44rem,85vw)] grid-cols-2 gap-2 rounded-aurora-2 border border-aurora-border-strong bg-aurora-panel-strong p-3 shadow-aurora-panel md:grid-cols-3">
                <Select value={tool} onValueChange={(value) => { setTool(value); resetPaging() }}><SelectTrigger className="h-10 w-full"><SelectValue placeholder="Target" /></SelectTrigger><SelectContent><SelectItem value={ALL}>All targets</SelectItem>{toolOptions.map((name) => <SelectItem key={name} value={name}>{name}</SelectItem>)}</SelectContent></Select>
                <Select value={capability} onValueChange={(value) => { setCapability(value); resetPaging() }}><SelectTrigger className="h-10 w-full"><SelectValue placeholder="Feature" /></SelectTrigger><SelectContent><SelectItem value={ALL}>All features</SelectItem>{capabilityOptions.map((name) => <SelectItem key={name} value={name}>{name}</SelectItem>)}</SelectContent></Select>
                <Select value={operation} onValueChange={(value) => { setOperation(value); resetPaging() }}><SelectTrigger className="h-10 w-full"><SelectValue placeholder="Operation" /></SelectTrigger><SelectContent><SelectItem value={ALL}>All operations</SelectItem>{operationOptions.map((name) => <SelectItem key={name} value={name}>{name}</SelectItem>)}</SelectContent></Select>
                <Select value={subjectScope} onValueChange={(value) => { setSubjectScope(value); resetPaging() }}><SelectTrigger className="h-10 w-full"><SelectValue placeholder="Permission" /></SelectTrigger><SelectContent><SelectItem value={ALL}>All permissions</SelectItem><SelectItem value="shared">Shared</SelectItem><SelectItem value="subject">Signed-in account</SelectItem></SelectContent></Select>
                <Select value={agent} onValueChange={(value) => { setAgent(value); setClientName(''); setClientVersion(''); setAgentId(''); resetPaging() }}><SelectTrigger className="h-10 w-full"><SelectValue placeholder="Caller" /></SelectTrigger><SelectContent><SelectItem value={ALL}>All callers</SelectItem>{agentOptions.map(([id, label]) => <SelectItem key={id} value={id}>{label}</SelectItem>)}</SelectContent></Select>
                <Select value={errorKind} onValueChange={(value) => { setErrorKind(value); if (value !== ALL) setOutcome('failed'); resetPaging() }}><SelectTrigger className="h-10 w-full"><SelectValue placeholder="Failure kind" /></SelectTrigger><SelectContent><SelectItem value={ALL}>All failure kinds</SelectItem>{errorOptions.map((kind) => <SelectItem key={kind} value={kind}>{kind}</SelectItem>)}</SelectContent></Select>
                {showIps ? <Select value={ip} onValueChange={(value) => { setIp(value); resetPaging() }}><SelectTrigger className="h-10 w-full"><SelectValue placeholder="IP" /></SelectTrigger><SelectContent><SelectItem value={ALL}>All IPs</SelectItem>{ipOptions.map((addr) => <SelectItem key={addr} value={addr}>{addr}</SelectItem>)}</SelectContent></Select> : null}
              </div>
            </details>
          </OrbitToolbar>
        </div>

        <div className="md:hidden">
          <UsageCallCards calls={data?.calls} isLoading={isLoading} error={error} onRetry={() => { void mutate() }} onSelectCall={setSelectedCall} />
        </div>
        {/* Dense desktop table. Phones get purpose-built cards above instead of horizontal scrolling. */}
        <div className="hidden min-w-0 md:block">
          <OrbitTable
            columns={columns}
            rows={data?.calls ?? []}
            rowKey={(call) => call.id}
            rowLabel={(call) => `Details of call ${callTarget(call)} from ${formatRelativeTime(call.ts)}`}
            onOpen={(call) => setSelectedCall(call)}
            empty={tableEmpty}
            minWidth={820}
          />
        </div>

        {/* Cursor pagination keeps deep pages O(page size), even over large retained windows. */}
        <div className="observe-footer">
          <span>{tool !== ALL ? <OrbitButton tone="ghost" icon={<X />} onClick={() => { setTool(ALL); resetPaging() }}>Clear tool {splitTarget(tool).tool}</OrbitButton> : null}</span>
          <span className="observe-footer-pager">
            <OrbitButton
              icon={<ChevronLeft />}
              disabled={pageIndex === 0}
              onClick={() => setCursorStack((stack) => stack.length > 1 ? stack.slice(0, -1) : stack)}
            >
              Prev
            </OrbitButton>
            <span>Page {pageIndex + 1}</span>
            <OrbitButton
              disabled={!data?.next_cursor}
              onClick={() => data?.next_cursor && setCursorStack((stack) => [...stack, data.next_cursor ?? null])}
            >
              Next <ChevronRight aria-hidden="true" />
            </OrbitButton>
          </span>
        </div>
      </div>

      <UsageCallDetail
        call={selectedCall}
        onClose={() => setSelectedCall(null)}
        tokensCollected={showTokens}
        ipsCollected={showIps}
        surfacesCollected={showSurfaces}
      />
    </>
  )
}


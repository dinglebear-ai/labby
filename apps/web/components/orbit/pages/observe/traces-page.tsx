'use client'

import { Suspense, useMemo, useState } from 'react'
import { useSearchParams } from 'next/navigation'
import useSWR from 'swr'
import { ChevronRight, GitBranch, RefreshCw } from 'lucide-react'
import { AppHeader } from '@/components/app-header'
import { OrbitBadge, OrbitButton, OrbitCellName, OrbitPageHead, OrbitToolbar } from '@/components/orbit/orbit-page'
import { queryServerLogs, ServerLogsApiError } from '@/lib/api/server-logs-client'
import { buildTraceSummary } from '@/lib/observability/trace-model'
import { formatDuration, formatRelativeTime } from '@/lib/dashboard/dashboard-metrics'
import type { RequestTrace, ServerLogEntry } from '@/lib/types/traces'
import { cn } from '@/lib/utils'

const TRACE_QUERY_LIMIT = 500
const TRACE_GRID = 'minmax(0, 1.4fr) minmax(0, 1fr) minmax(120px, 240px) minmax(0, .6fr) minmax(0, .8fr) 40px'
const SLOW_TRACE_MS = 1_000
const TRACE_CHIPS = {
  slow: (trace: RequestTrace) => trace.elapsed_ms >= SLOW_TRACE_MS,
  errors: (trace: RequestTrace) => trace.outcome === 'failed',
}
type TraceChip = 'all' | keyof typeof TRACE_CHIPS

function valueLabel(value: unknown): string {
  if (value === null || value === undefined) return '—'
  if (typeof value === 'string') return value
  if (typeof value === 'number' || typeof value === 'boolean') return String(value)
  return JSON.stringify(value)
}

/**
 * The Traces page from the Orbit prototype: correlated request flows from the
 * retained server log window as a table with a waterfall column. Rows expand
 * to every event; `?search=` hands off a filter from Activity.
 */
export function TracesPage() {
  return <Suspense fallback={null}><TracesRoute /></Suspense>
}

function TracesRoute() {
  const params = useSearchParams()
  const initialSearch = params.get('search') ?? ''
  return <TracesExplorer key={initialSearch} initialSearch={initialSearch} />
}

function TracesExplorer({ initialSearch }: { initialSearch: string }) {
  const [search, setSearch] = useState(initialSearch)
  const [chip, setChip] = useState<TraceChip>('all')
  const { data, error, isLoading, isValidating, mutate } = useSWR(
    ['server-traces', TRACE_QUERY_LIMIT],
    () => queryServerLogs({
      limit: TRACE_QUERY_LIMIT,
      max_scan_bytes: 4 * 1024 * 1024,
      stop_after_limit: true,
      correlated_only: true,
    }),
    { refreshInterval: 30_000, revalidateOnFocus: false },
  )
  const summary = useMemo(
    () => buildTraceSummary(data?.entries ?? [], { truncated: data?.truncated ?? false }),
    [data],
  )
  const traceErrorMessage = error instanceof ServerLogsApiError && error.status === 403
    ? 'Retained traces require the lab:admin scope.'
    : error instanceof Error
      ? error.message
      : 'Could not load retained traces.'
  const needle = search.trim().toLowerCase()
  const searched = needle
    ? summary.traces.filter((trace) =>
        `${trace.id} ${trace.surface} ${trace.service} ${trace.action} ${trace.error_kind ?? ''} ${trace.upstreams.join(' ')}`
          .toLowerCase()
          .includes(needle),
      )
    : summary.traces
  const traces = searched.filter((trace) => chip === 'all' || TRACE_CHIPS[chip](trace))
  // Waterfalls share one scale so bar length compares durations across rows.
  const scaleMs = Math.max(1, ...traces.map(traceSpanMs))

  return (
    <>
      <AppHeader breadcrumbs={[{ label: 'Traces' }]} />
      <div className="orbit-page" data-observe-page="traces">
        <OrbitPageHead
          eyebrow="Observe"
          title="Traces"
          sub="Correlated request flows from client to server and back, with every span."
        />

        <OrbitToolbar
          search={search}
          onSearch={setSearch}
          placeholder="Filter traces"
          chips={[
            { id: 'all', label: 'All', count: searched.length },
            { id: 'slow', label: 'Slow', count: searched.filter(TRACE_CHIPS.slow).length },
            { id: 'errors', label: 'Errors', count: searched.filter(TRACE_CHIPS.errors).length },
          ]}
          active={chip}
          onChip={(id) => setChip(id as TraceChip)}>
          <OrbitButton tone="ghost" aria-label="Refresh" title="Refresh" icon={<RefreshCw className={cn(isValidating && 'animate-spin')} />} onClick={() => void mutate()} disabled={isValidating} />
        </OrbitToolbar>

        <section className="orbit-card orbit-table-wrap" aria-label="Request flow">
          <div className="orbit-tbl" role="table" style={{ minWidth: 760 }}>
            <div className="orbit-th" role="row" style={{ gridTemplateColumns: TRACE_GRID }}>
              <span role="columnheader">Trace</span>
              {/* Client identity is not in the retained trace events; the request surface is. */}
              <span role="columnheader">Surface</span>
              <span role="columnheader">Waterfall</span>
              {/* Traces are rebuilt from correlated log events, not spans. */}
              <span role="columnheader">Events</span>
              <span role="columnheader">Duration</span>
              <span aria-hidden="true" />
            </div>

            {error && !data ? (
              <div className="orbit-empty" role="alert" style={{ color: 'var(--aurora-error)' }}>{traceErrorMessage}</div>
            ) : traces.length === 0 ? (
              <div className="orbit-empty">
                {isLoading ? 'Loading retained traces…' : 'No request traces match this search.'}
              </div>
            ) : (
              traces.map((trace) => (
                <details key={trace.id} role="row">
                  <summary className="orbit-tr" style={{ gridTemplateColumns: TRACE_GRID }}>
                    <span role="cell" className="orbit-td">
                      <OrbitCellName icon={<GitBranch />} tone={trace.outcome === 'ok' ? 'accent' : trace.outcome === 'failed' ? 'error' : 'warn'} mono>
                        {trace.service}.{trace.action}
                      </OrbitCellName>
                    </span>
                    <span role="cell" className="orbit-td orbit-muted">{trace.surface}</span>
                    <span role="cell" className="orbit-td"><TraceWaterfall trace={trace} scaleMs={scaleMs} /></span>
                    <span role="cell" className="orbit-td">{trace.events.length}</span>
                    <span role="cell" className="orbit-td orbit-muted">{formatDuration(trace.elapsed_ms)}</span>
                    <span role="cell" className="orbit-td orbit-td-trail"><ChevronRight size={14} className="observe-row-chevron" aria-hidden="true" /></span>
                  </summary>
                  <div className="observe-trace-detail">
                    <div className="mb-3 flex flex-wrap gap-2">
                      <span className="orbit-mono orbit-muted">{trace.id} · started {formatRelativeTime(trace.started_at)}</span>
                      <OrbitBadge tone={trace.outcome === 'ok' ? 'success' : trace.outcome === 'failed' ? 'error' : 'warn'}>{trace.outcome}</OrbitBadge>
                      <OrbitBadge tone="neutral">{trace.events.length} events</OrbitBadge>
                      {trace.upstreams.length > 0 ? <OrbitBadge tone="protocol">{trace.upstreams.join(', ')}</OrbitBadge> : null}
                      {trace.actor_key ? <OrbitBadge tone="neutral">actor {trace.actor_key.slice(0, 12)}</OrbitBadge> : null}
                      {trace.error_kind ? <OrbitBadge tone="error">{trace.error_kind}</OrbitBadge> : null}
                      {trace.response_bytes > 0 ? <OrbitBadge tone="neutral">{trace.response_bytes.toLocaleString()} bytes</OrbitBadge> : null}
                      {trace.input_tokens + trace.output_tokens > 0 ? (
                        <OrbitBadge tone="neutral">{trace.input_tokens + trace.output_tokens} tokens</OrbitBadge>
                      ) : null}
                    </div>
                    <ol className="relative ml-2 border-l border-aurora-border-strong pl-4">
                      {trace.events.map((event, index) => (
                        <li key={`${event.file}:${event.timestamp}:${index}`} className="relative pb-2.5 last:pb-0">
                          <span className="absolute -left-[21px] top-1 size-2 rounded-full border border-aurora-accent-primary/50 bg-aurora-page-bg" />
                          <div className="flex flex-wrap items-baseline justify-between gap-2">
                            <span className="font-mono text-[12px] text-aurora-text-primary">
                              {event.message ?? `${event.service ?? 'runtime'}.${event.action ?? 'event'}`}
                            </span>
                            <span className="text-[11px] tabular-nums text-aurora-text-muted">
                              {event.timestamp ? new Date(event.timestamp).toLocaleTimeString() : 'No timestamp'}
                            </span>
                          </div>
                          <div className="mt-[3px] flex flex-wrap gap-x-3 gap-y-1 text-[11px] text-aurora-text-muted">
                            {['event', 'upstream', 'operation', 'kind', 'elapsed_ms', 'response_bytes'].map((key) =>
                              event.fields[key] === undefined ? null : (
                                <span key={key}><span className="text-aurora-text-subtle">{key}</span> {valueLabel(event.fields[key])}</span>
                              ),
                            )}
                          </div>
                        </li>
                      ))}
                    </ol>
                  </div>
                </details>
              ))
            )}
          </div>
        </section>
        <p className="observe-footer" style={{ margin: 0 }}>
          {`${traces.length} correlated requests${data?.truncated ? ' · bounded sample' : ''} · ${summary.failed} failed · ${summary.incomplete} incomplete · p50 ${formatDuration(summary.p50_ms)} · p95 ${formatDuration(summary.p95_ms)} · ${summary.upstreams.length} upstreams · ${(data?.scanned_lines ?? 0).toLocaleString()} lines scanned${data?.malformed_lines ? ` · ${data.malformed_lines} malformed` : ''} · correlated_only · ${TRACE_QUERY_LIMIT} line window · requires lab:admin`}
        </p>
      </div>
    </>
  )
}

function eventTime(event: ServerLogEntry): number | null {
  const parsed = event.timestamp ? Date.parse(event.timestamp) : Number.NaN
  return Number.isFinite(parsed) ? parsed : null
}

/** Wall span of a trace: its measured duration, or its first-to-last event spread. */
function traceSpanMs(trace: RequestTrace): number {
  const times = trace.events.map(eventTime).filter((value): value is number => value !== null)
  const spread = times.length > 1 ? Math.max(...times) - Math.min(...times) : 0
  return Math.max(trace.elapsed_ms, spread)
}

/**
 * Waterfall from real events: the request bar spans the trace's duration on a
 * shared scale, and each event that reports `elapsed_ms` (upstream calls,
 * dispatch spans) is drawn where it ran, ending at its own timestamp.
 */
function TraceWaterfall({ trace, scaleMs }: { trace: RequestTrace; scaleMs: number }) {
  const span = traceSpanMs(trace)
  const pct = (ms: number) => Math.max(0, Math.min(100, (ms / scaleMs) * 100))
  const rootTone = trace.outcome === 'failed' ? 'observe-wf-seg-error' : trace.outcome === 'incomplete' ? 'observe-wf-seg-warn' : ''
  const children = trace.events.flatMap((event) => {
    const end = eventTime(event)
    const elapsed = event.fields.elapsed_ms
    if (end === null || typeof elapsed !== 'number' || !Number.isFinite(elapsed) || elapsed <= 0 || !event.fields.upstream) return []
    const start = end - elapsed - trace.started_at
    return [{ left: pct(Math.max(0, start)), width: Math.max(1.5, pct(elapsed)), failed: event.level === 'ERROR' }]
  })
  return (
    <span className="observe-wf" role="img" aria-label={`${formatDuration(trace.elapsed_ms)}, ${children.length} upstream span${children.length === 1 ? '' : 's'}`}>
      <span className={cn('observe-wf-seg', rootTone)} style={{ left: 0, width: `${Math.max(2, pct(span))}%`, opacity: children.length ? 0.45 : 1 }} />
      {children.map((child, index) => (
        <span key={index} className={cn('observe-wf-seg', child.failed ? 'observe-wf-seg-error' : 'observe-wf-seg-protocol')} style={{ left: `${child.left}%`, width: `${child.width}%` }} />
      ))}
    </span>
  )
}

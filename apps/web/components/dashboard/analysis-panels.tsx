'use client'

import { Activity, Server } from 'lucide-react'
import { DashboardPanel } from './panel'
import { MetricBarList, type MetricBarItem } from './metric-bars'
import { WINDOW_LABELS, formatCompactNumber } from '@/lib/dashboard/dashboard-metrics'
import type { DashboardMetrics, MetricsWindow, UpstreamUsage } from '@/lib/types/metrics'

// ── Upstreams ────────────────────────────────────────────────────────────

export function UpstreamsPanel({ upstreams, onSelect, window }: { upstreams: UpstreamUsage[]; onSelect?: (name: string) => void; window?: MetricsWindow }) {
  const items: MetricBarItem[] = upstreams.map((u) => ({
    key: u.name,
    label: u.name,
    value: u.calls,
    display: u.failed > 0 ? `${formatCompactNumber(u.calls)} · ${u.failed} err` : formatCompactNumber(u.calls),
    onSelect: onSelect ? () => onSelect(u.name) : undefined,
  }))
  return (
    <DashboardPanel
      title="Most active servers"
      icon={<Server className="size-4" />}
      meta={window ? `by calls · ${WINDOW_LABELS[window]}` : `${upstreams.length} server${upstreams.length === 1 ? '' : 's'}`}
    >
      <MetricBarList items={items} mono />
    </DashboardPanel>
  )
}

// ── Call outcomes ────────────────────────────────────────────────────────

/**
 * Succeeded / failed split for the window, with the leading error kinds.
 * Mirrors the mock's "Call Outcomes" rail panel.
 */
export function CallOutcomesPanel({
  toolCalls,
  errors,
  window: metricsWindow,
  onSelectOutcome,
  onSelectError,
}: {
  toolCalls: DashboardMetrics['tool_calls']
  errors: DashboardMetrics['errors']
  window: MetricsWindow
  onSelectOutcome?: (outcome: 'ok' | 'failed') => void
  onSelectError?: (kind: string) => void
}) {
  const labels: Record<string, string> = { upstream_error: 'Upstream error', timeout: 'Timed out', timed_out: 'Timed out', response_too_large: 'Response too large', connection_failed: 'Connection failed' }
  const reportedFailures = errors.by_kind.reduce((sum, entry) => sum + entry.count, 0)
  const items: MetricBarItem[] = [
    { key: 'succeeded', label: 'Succeeded', tone: 'success', value: toolCalls.succeeded, display: formatCompactNumber(toolCalls.succeeded), onSelect: onSelectOutcome ? () => onSelectOutcome('ok') : undefined },
    ...errors.by_kind.map(entry => ({ key: `error:${entry.kind}`, label: Object.hasOwn(labels, entry.kind) ? labels[entry.kind] : entry.kind, value: entry.count, display: formatCompactNumber(entry.count), tone: entry.kind === 'timeout' || entry.kind === 'timed_out' ? 'warn' as const : entry.kind === 'response_too_large' ? 'pink' as const : 'error' as const, onSelect: onSelectError ? () => onSelectError(entry.kind) : undefined })),
    ...(toolCalls.failed > reportedFailures ? [{ key: 'other-failures', label: errors.by_kind.length ? 'Other failures' : 'Failed', value: toolCalls.failed - reportedFailures, display: formatCompactNumber(toolCalls.failed - reportedFailures), tone: 'error' as const, onSelect: onSelectOutcome ? () => onSelectOutcome('failed') : undefined }] : []),
  ]

  return (
    <DashboardPanel
      title="Call outcomes"
      icon={<Activity className="size-4" />}
      meta={WINDOW_LABELS[metricsWindow]}
      action={onSelectOutcome ? <button type="button" onClick={() => onSelectOutcome('failed')} title="Show all failed calls" className="rounded px-1 py-0.5 text-[10px] tabular-nums text-aurora-error hover:bg-aurora-hover-bg focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-aurora-accent-primary">{formatCompactNumber(toolCalls.failed)} failed</button> : null}
    >
      <MetricBarList items={items} maxValue={toolCalls.total} />
    </DashboardPanel>
  )
}

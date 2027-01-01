'use client'

import { useState, type ReactNode } from 'react'
import Link from 'next/link'
import { Bot, Globe, HardDrive, TrendingDown } from 'lucide-react'
import { useMayOpenPage } from '@/components/auth/page-access'
import { DashboardPanel } from './panel'
import { MetricBarList } from './metric-bars'
import { readableTarget } from '@/lib/dashboard/readable-target'
import { dashPill } from './ui'
import { formatCompactNumber, WINDOW_LABELS } from '@/lib/dashboard/dashboard-metrics'
import type {
  ActorKind,
  ActorUsageEntry,
  DashboardMetrics,
  MetricsWindow,
  ToolUsageEntry,
} from '@/lib/types/metrics'
import { cn } from '@/lib/utils'

const ROW_BASE = '-mx-2 flex w-full items-center gap-3 rounded-aurora-1 px-2 py-1 text-left'
const ROW_INTERACTIVE =
  'transition-colors hover:bg-aurora-hover-bg focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-aurora-accent-primary/40'

function RowShell({
  onClick,
  children,
}: {
  onClick?: () => void
  children: ReactNode
}) {
  if (onClick) {
    return (
      <button type="button" onClick={onClick} className={cn(ROW_BASE, ROW_INTERACTIVE)}>
        {children}
      </button>
    )
  }
  return <div className={ROW_BASE}>{children}</div>
}

const ACTOR_FACETS: Array<{ key: ActorKind; label: string; unit: string }> = [
  { key: 'subject', label: 'Subjects', unit: 'subject' },
  { key: 'client', label: 'Clients', unit: 'client' },
  { key: 'agent', label: 'Agents', unit: 'agent' },
  { key: 'unknown', label: 'Unknown', unit: 'unknown identity' },
  { key: 'device', label: 'Devices', unit: 'device' },
  { key: 'ip', label: 'IPs', unit: 'IP' },
]

function ActorIcon({ kind }: { kind: ActorKind }) {
  if (kind === 'agent') return <Bot className="size-3.5 shrink-0 text-aurora-accent-strong" />
  if (kind === 'device') return <HardDrive className="size-3.5 shrink-0 text-aurora-text-muted" />
  return <Globe className="size-3.5 shrink-0 text-aurora-text-muted" />
}

function ActorRowContent({ entry, maxCalls }: { entry: ActorUsageEntry; maxCalls: number }) {
  const ratio = maxCalls > 0 ? Math.max(0, Math.min(100, entry.calls / maxCalls * 100)) : 0
  const initials = entry.label.split(/\s+/).filter(Boolean).slice(0, 2).map(word => Array.from(word)[0]).join('').toUpperCase()
  return (
    <span title={entry.detail ?? entry.id} className="flex min-w-0 flex-1 flex-col gap-1.5 py-0.5">
      <span className="flex min-w-0 items-center gap-2">
      {entry.kind === 'agent' ? <span aria-hidden="true" className="grid size-[18px] shrink-0 place-items-center rounded-[6px] border border-aurora-accent-pink-deep/35 bg-aurora-accent-pink/10 text-[8.5px] font-bold text-aurora-accent-pink">{initials}</span> : <ActorIcon kind={entry.kind} />}
      <span
        className={cn(
          'min-w-0 flex-1 truncate text-[12px] font-medium text-aurora-text-primary',
          entry.kind === 'ip' && 'font-mono text-[13px]',
        )}
      >
        {entry.label}
      </span>
      <span className="shrink-0 text-[11px] font-semibold tabular-nums text-aurora-text-muted">
        {formatCompactNumber(entry.calls)} calls
      </span>
      </span>
      <span aria-hidden="true" className="h-[3px] overflow-hidden rounded-full bg-aurora-control-surface"><span data-actor-volume-bar className="block h-full rounded-full bg-gradient-to-r from-aurora-accent-pink-deep to-aurora-accent-pink" style={{ width: `${ratio}%` }}/></span>
    </span>
  )
}

/**
 * Busiest actors, ranked within a single population. Agents, devices, and
 * source IPs are separate facets — never compared in one count.
 */
export function MostActivePanel({
  actors,
  window,
  onSelectActor,
  actorKindsCollected = true,
  overviewMode = false,
}: {
  actors: DashboardMetrics['actors']
  window: MetricsWindow
  onSelectActor: (entry: ActorUsageEntry) => void
  actorKindsCollected?: boolean
  overviewMode?: boolean
}) {
  const mayOpenUsage = useMayOpenPage()('/usage')
  const preferredFacet: ActorKind = actors.client?.active ? 'client' : actors.subject?.active ? 'subject' : actors.agent.active ? 'agent' : actors.unknown ? 'unknown' : 'agent'
  const [facet, setFacet] = useState<ActorKind>(() => preferredFacet)
  const activeFacet = overviewMode ? preferredFacet : facet
  const current = actors[activeFacet] ?? { active: 0, top: [] }
  const meta = ACTOR_FACETS.find((f) => f.key === activeFacet)!
  const top = current.top.slice(0, 5)
  const maxCalls = Math.max(0, ...top.map(entry => entry.calls))

  return (
    <DashboardPanel
      title={actorKindsCollected ? `Most active ${meta.label.toLowerCase()}` : actors.unknown ? 'Most active unknown identities' : 'Most active subjects'}
      iconTone="pink"
      icon={<Bot className="size-4" />}
      meta={overviewMode
        ? WINDOW_LABELS[window]
        : actorKindsCollected
          ? `${current.active} ${meta.unit}${current.active === 1 ? '' : 's'}`
          : `${current.active} subject${current.active === 1 ? '' : 's'}`}
    >
      {actorKindsCollected && !overviewMode ? <div
        role="tablist"
        aria-label="Actor facet"
        className="inline-flex items-center gap-1 rounded-aurora-2 border border-aurora-border-strong bg-aurora-control-surface p-0.5"
      >
        {ACTOR_FACETS.filter(f => actors[f.key] && (actors.subject ? !['device', 'ip'].includes(f.key) : !['subject', 'client', 'unknown'].includes(f.key))).map((f) => {
          const active = f.key === facet
          return (
            <button
              key={f.key}
              type="button"
              role="tab"
              aria-selected={active}
              onClick={() => setFacet(f.key)}
              className={cn(
                'flex-1 rounded-aurora-1 border px-2 py-1 text-xs font-semibold transition-colors',
                'focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-aurora-accent-primary/40',
                dashPill(active),
              )}
            >
              {f.label}
            </button>
          )
        })}
      </div> : null}

      {top.length === 0 ? (
        <p className="text-sm text-aurora-text-muted">No {meta.unit} activity in this window.</p>
      ) : (
        <ul className="flex flex-col gap-0.5">
          {top.map((entry) =>
            entry.kind === 'ip' ? (
              <li key={entry.id}>
                {mayOpenUsage ? <Link
                  href={`/usage?ip=${encodeURIComponent(entry.id)}&window=${window}`}
                  className={cn(ROW_BASE, ROW_INTERACTIVE)}
                >
                  <ActorRowContent entry={entry} maxCalls={maxCalls} />
                </Link> : <div className={ROW_BASE}><ActorRowContent entry={entry} maxCalls={maxCalls} /></div>}
              </li>
            ) : (
              <li key={entry.id}>
                <RowShell onClick={() => onSelectActor(entry)}>
                  <ActorRowContent entry={entry} maxCalls={maxCalls} />
                </RowShell>
              </li>
            ),
          )}
        </ul>
      )}
    </DashboardPanel>
  )
}

/** Lowest-traffic upstream targets — candidates to prune or investigate. */
export function LeastUsedPanel({
  tools,
  distinct,
  onSelect,
}: {
  tools: ToolUsageEntry[]
  distinct: number
  onSelect?: (tool: string) => void
}) {
  return (
    <DashboardPanel title="Least used tools" iconTone="warn" icon={<TrendingDown className="size-4" />} meta={`of ${distinct} distinct`}>
      <MetricBarList tone="warn" empty="No upstream calls in this window." items={tools.slice(0, 4).map(tool => ({
        key: tool.id ?? tool.name, label: readableTarget(tool.label ?? tool.name), title: tool.name, value: tool.calls,
        display: `${formatCompactNumber(tool.calls)} calls`,
        onSelect: onSelect ? () => onSelect(tool.name) : undefined,
      }))}/>
    </DashboardPanel>
  )
}

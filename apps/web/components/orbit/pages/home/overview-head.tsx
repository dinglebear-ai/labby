'use client'

import { summarizeCapabilities } from '@/lib/gateway-capabilities'
import * as React from 'react'
import Link from 'next/link'
import { useGatewayNotifications } from '@/lib/notification-acknowledgements'
import { describeGatewayOperationalState } from '@/lib/gateway-operational-state'
import { Cable, RotateCw, TriangleAlert } from 'lucide-react'

import { useMayOpenPage } from '@/components/auth/page-access'
import { OrbitButton, OrbitPageHead, type OrbitTone } from '@/components/orbit/orbit-page'
import { formatCompactNumber, WINDOW_LABELS } from '@/lib/dashboard/dashboard-metrics'
import type { LiveFleetStats } from '@/lib/dashboard/dashboard-metrics'
import {
  type DashboardMetrics,
  type MetricsWindow,
} from '@/lib/types/metrics'
import type { Gateway } from '@/lib/types/gateway'
import type { MapRead } from '@/components/orbit/use-gateway-map-data'
import { gatewaysNeedingAttention } from './attention-model'

/**
 * The Home Overview page head from the Orbit prototype: the "Home" eyebrow,
 * the Overview title with a live status badge, the map hero's heartbeat line
 * ("calls · servers healthy"), and the window, refresh and Needs attention
 * actions. Below it sit the stat tiles (each a drill-down) and the fleet
 * health strip.
 */

type Tone = 'default' | 'success' | 'warning' | 'error' | 'info' | 'secondary' | 'tertiary'

const TONE_COLOR: Record<Tone, string> = {
  default: 'var(--aurora-text-primary)',
  success: 'var(--aurora-success)',
  warning: 'var(--aurora-warn)',
  error: 'var(--aurora-error)',
  info: 'var(--aurora-accent-strong)',
  secondary: 'var(--aurora-accent-pink)',
  tertiary: 'var(--aurora-protocol-strong)',
}

type HeroStat = {
  label: string
  value: string | number
  tone?: Tone
  href?: string
}

/** Rolling-window choice, drawn as the prototype's filter chips. */
function WindowChips({
  value,
  onChange,
}: {
  value: MetricsWindow
  onChange: (window: MetricsWindow) => void
}) {
  return (
    <div role="tablist" aria-label="Activity window" className="orbit-chips">
      {(['1h', '24h', '7d', '30d'] as const).map((window) => (
        <button
          key={window}
          type="button"
          data-visible-label="1"
          role="tab"
          className="orbit-filter-chip"
          aria-selected={window === value}
          onClick={() => onChange(window)}
        >
          {window}
        </button>
      ))}
    </div>
  )
}

/** Live "updated Ns ago" ticker for the refresh action. */
function useSecondsSince(stamp: number | null): number | null {
  const [, force] = React.useReducer((n: number) => n + 1, 0)
  React.useEffect(() => {
    const id = setInterval(force, 15_000)
    return () => clearInterval(id)
  }, [])
  return stamp === null ? null : Math.max(0, Math.round((Date.now() - stamp) / 1000))
}

function formatAgo(seconds: number): string {
  if (seconds < 60) return `updated ${seconds}s ago`
  if (seconds < 3600) return `updated ${Math.floor(seconds / 60)}m ago`
  return `updated ${Math.floor(seconds / 3600)}h ago`
}

function gatewayTone(gateway: Gateway): { color: string; state: string } {
  const operational = describeGatewayOperationalState(gateway)
  if (operational.kind === 'idle') return { color: 'var(--aurora-text-muted)', state: operational.label.toLowerCase() }
  if (operational.kind === 'disabled') return { color: 'var(--aurora-text-muted)', state: 'disabled' }
  if (operational.kind === 'disconnected') return { color: 'var(--aurora-error)', state: 'disconnected' }
  if (operational.kind === 'degraded') return { color: 'var(--aurora-warn)', state: 'needs attention' }
  if (operational.kind === 'discovering') return { color: 'var(--aurora-accent-strong)', state: 'discovering' }
  return { color: 'var(--aurora-success)', state: 'healthy' }
}

function StatTile({ stat }: { stat: HeroStat }) {
  const mayOpen = useMayOpenPage()
  const content = (
    <>
      <span className="hs-tile-label">{stat.label}</span>
      <span data-overview-quantity={stat.label} className="hs-tile-value" style={{ color: TONE_COLOR[stat.tone ?? 'default'] }}>
        {typeof stat.value === 'number' ? stat.value.toLocaleString('en-US') : stat.value}
      </span>
    </>
  )
  if (stat.href && mayOpen(stat.href)) {
    return <Link href={stat.href} title={`${stat.label} — open details`} className="hs-tile">{content}</Link>
  }
  return <div title={stat.label} className="hs-tile">{content}</div>
}

/** One square per server; the whole strip opens the Gateway space where the session may. */
function FleetHealth({ gateways, healthy, total }: { gateways: Gateway[]; healthy: number; total: number }) {
  const mayOpen = useMayOpenPage()
  const content = (
    <>
      <span className="hs-fleet-label">Fleet health</span>
      <span className="hs-fleet-squares">
        {gateways.map((gateway) => {
          const tone = gatewayTone(gateway)
          return <span key={gateway.id} title={`${gateway.name} — ${tone.state}`} style={{ background: tone.color }} />
        })}
      </span>
      <span className="hs-fleet-count">{healthy}/{total} healthy</span>
    </>
  )
  return mayOpen('/gateways')
    ? <Link href="/gateways" className="hs-fleet" title="Fleet health — one square per server. Click to open Gateway.">{content}</Link>
    : <div className="hs-fleet" title="Fleet health — one square per server.">{content}</div>
}

export function OverviewHead({
  gateways,
  serversRead = 'ready',
  live,
  metrics,
  activeWindow,
  onWindowChange,
  onRefresh,
  loadedAt,
  metricsStale = false,
  children,
}: {
  gateways: Gateway[]
  /** Until the server list is `ready`, server counts are unknown rather than zero. */
  serversRead?: MapRead
  live: LiveFleetStats
  metrics: DashboardMetrics | undefined
  activeWindow: MetricsWindow
  onWindowChange: (window: MetricsWindow) => void
  onRefresh: () => void
  /** Epoch ms of the last successful metrics load, for the "updated Ns ago" ticker. */
  loadedAt: number | null
  metricsStale?: boolean
  /** Shown between the title and the figures: the map, on a phone. */
  children?: React.ReactNode
}) {
  const secondsSinceLoad = useSecondsSince(loadedAt)
  const mayOpen = useMayOpenPage()

  const { isDismissed } = useGatewayNotifications()
  const activeGatewayStates = gateways
    .filter((gateway) => gateway.enabled !== false)
    .map((gateway) => ({ gateway, operational: describeGatewayOperationalState(gateway) }))
  const attention = activeGatewayStates.filter(({ operational }) => operational.needsAttention)
  const discovering = activeGatewayStates.filter(({ operational }) => operational.kind === 'discovering')
  const idle = activeGatewayStates.filter(({ operational }) => operational.kind === 'idle')
  const troubled = gatewaysNeedingAttention(gateways, isDismissed)
  const healthyCount = activeGatewayStates.filter(({ operational }) => operational.kind === 'healthy').length
  const allHealthy = activeGatewayStates.length > 0 && healthyCount === activeGatewayStates.length
  const pulseTone: OrbitTone = attention.length > 0
    ? 'warn'
    : discovering.length > 0
      ? 'accent'
      : allHealthy
        ? 'success'
        : 'neutral'
  const known = serversRead === 'ready'
  const pulseLabel = !known
    ? serversRead === 'failed' ? 'servers unavailable' : 'loading servers'
    : gateways.length === 0
    ? 'no servers'
    : activeGatewayStates.length === 0
      ? 'no active servers'
      : attention.length > 0
        ? troubled.length === 0
          ? 'no unacknowledged alerts'
          : `${troubled.length} need${troubled.length === 1 ? 's' : ''} attention`
        : discovering.length > 0
          ? `${discovering.length} discovering`
          : idle.length > 0
            ? `${idle.length} not checked or idle`
            : 'all systems nominal'

  const activeStatuses = gateways.filter(gateway => gateway.enabled !== false).map(gateway => gateway.status)
  const promptSummary = summarizeCapabilities(activeStatuses, 'prompts')
  const resourceSummary = summarizeCapabilities(activeStatuses, 'resources')
  const partialCatalog = (live.incompleteTools ?? 0) > 0 || promptSummary.incomplete > 0 || resourceSummary.incomplete > 0
  const usageHref = `/usage/?window=${activeWindow}`
  const stats: HeroStat[] = [
    { label: 'Connected', value: known ? live.connectedServers : '—', tone: known ? 'success' : 'default', href: '/gateways/' },
    { label: 'Offline', value: known ? live.offlineServers : '—', tone: !known ? 'default' : live.offlineServers > 0 ? 'warning' : 'success', href: '/gateways/' },
    { label: 'Tools', value: known ? live.exposedTools : '—', tone: 'secondary', href: '/tools/' },
    { label: 'Prompts', value: known ? promptSummary.exposed : '—', tone: 'info', href: '/gateways/' },
    { label: 'Resources', value: known ? resourceSummary.exposed : '—', tone: 'info', href: '/gateways/' },
    {
      label: 'Upstream calls',
      value: metrics ? formatCompactNumber(metrics.tool_calls.total) : '—',
      tone: metrics ? 'info' : 'default',
      href: usageHref,
    },
    {
      label: 'Failed',
      value: metrics ? formatCompactNumber(metrics.tool_calls.failed) : '—',
      tone: metrics && metrics.tool_calls.failed > 0 ? 'error' : metrics ? 'success' : 'default',
      href: `${usageHref}&outcome=failed`,
    },
    {
      label: 'Tokens (sample)',
      value: metrics?.collected.tokens ? formatCompactNumber(metrics.tokens.total) : '—',
      tone: metrics?.collected.tokens ? 'tertiary' : 'default',
      href: `${usageHref}&focus=tokens`,
    },
    {
      label: 'P95 latency',
      value: metrics ? `${Math.round(metrics.latency.p95)}ms` : '—',
      tone: metrics ? 'info' : 'default',
      href: `${usageHref}&focus=latency`,
    },
  ]

  // The prototype's heartbeat line: calls in the window, then fleet health.
  const sub = [
    metrics ? `${metrics.tool_calls.total.toLocaleString('en-US')} ${metrics.tool_calls.total === 1 ? 'call' : 'calls'} · ${WINDOW_LABELS[activeWindow].toLowerCase()}` : 'No usage sample for this window',
    known ? `${healthyCount} of ${live.totalServers} server${live.totalServers === 1 ? '' : 's'} healthy` : 'server health unknown',
  ].join(' · ')

  return (
    <>
      <OrbitPageHead
        eyebrow="Home"
        title="Overview"
        badge={{ tone: pulseTone, label: pulseLabel, pulse: pulseTone !== 'neutral' }}
        sub={sub}
        actions={
          <>
            <OrbitButton
              tone="ghost"
              icon={<RotateCw />}
              data-icon-text-control="1"
              onClick={onRefresh}
              title="Refresh"
              aria-label="Refresh"
            >
              {secondsSinceLoad === null ? 'No usage sample' : `${metricsStale || secondsSinceLoad > 90 ? 'Stale · ' : ''}${formatAgo(secondsSinceLoad)}`}
            </OrbitButton>
            <WindowChips value={activeWindow} onChange={onWindowChange} />
            {troubled.length > 0 ? (
              <Link href="/attention" data-visible-label="1" className="orbit-btn orbit-btn-outline">
                <TriangleAlert aria-hidden="true" />
                Needs attention · {troubled.length}
              </Link>
            ) : null}
            {mayOpen('/gateways') ? (
              <Link href="/gateways" data-visible-label="1" className="orbit-btn orbit-btn-outline">
                <Cable aria-hidden="true" />
                Manage servers
              </Link>
            ) : null}
          </>
        }
      />

      {children}
      <div className="hs-tiles" data-mobile-grid2="1">
        {stats.map((stat) => <StatTile key={stat.label} stat={stat} />)}
      </div>

      {partialCatalog ? (
        <p role="status" className="hs-note" title="Tools, prompts and resources show observed exposed counts. Some server catalogs have not been discovered or need refresh.">
          Partial catalog <span className="orbit-muted">· Counts reflect discovered servers</span>
        </p>
      ) : null}

      {known ? <FleetHealth gateways={gateways} healthy={healthyCount} total={live.totalServers} /> : null}
    </>
  )
}

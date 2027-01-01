'use client'

import { useEffect, useState } from 'react'
import { RefreshCw, Wrench } from 'lucide-react'
import { OverviewChartMenu } from '@/components/dashboard/chart-menu'
import { ToolVolumeLegend } from '@/components/dashboard/tool-volume-chart'
import { ConnectedClientsPanel, GatewayHostPanel, useOverviewRuntime } from '@/components/dashboard/runtime-panels'
import { useRouter } from 'next/navigation'
import dynamic from 'next/dynamic'
import { ServerVolumeChart, ServerVolumeLegend, useServerVolume } from '@/components/dashboard/server-volume-chart'
import { RecentServers } from '@/components/dashboard/recent-servers'
import { ReorderableOverview } from '@/components/dashboard/reorderable-overview'
import { AppHeader } from '@/components/app-header'
import { useMayOpenPage } from '@/components/auth/page-access'
import { useIsDesktop } from '@/components/console/console-shell-context'
import { Skeleton } from '@/components/ui/skeleton'
import { OverviewHead } from './overview-head'
import { LeastUsedPanel, MostActivePanel } from '@/components/dashboard/activity-insight-panels'
import { CallOutcomesPanel, UpstreamsPanel } from '@/components/dashboard/analysis-panels'
import { DashboardPanel } from '@/components/dashboard/panel'
import { ErrorNotice } from '@/components/dashboard/error-notice'
import { OrbitBanner, OrbitButton } from '@/components/orbit/orbit-page'
import { actorDrillTarget, type DrillTarget } from '@/components/dashboard/drill'
import { useGateways } from '@/lib/hooks/use-gateways'
import { useDashboardMetrics } from '@/lib/hooks/use-dashboard-metrics'
import {
  WINDOW_LABELS,
  buildLiveFleetStats,
} from '@/lib/dashboard/dashboard-metrics'
import type { MetricsWindow } from '@/lib/types/metrics'
import { metricsLoadState } from '@/lib/dashboard/dashboard-load-state'
import { getErrorMessage } from '@/lib/utils'

const ToolVolumeChart = dynamic(() =>
  import('@/components/dashboard/tool-volume-chart').then((module) => module.ToolVolumeChart),
)
const TopToolsChart = dynamic(() =>
  import('@/components/dashboard/top-tools-chart').then((module) => module.TopToolsChart),
)
const ToolDetailDrawer = dynamic(() =>
  import('@/components/dashboard/tool-detail-drawer').then((module) => module.ToolDetailDrawer),
)
const GatewayRoute = dynamic(() => import('@/components/orbit/gateway-route'), { ssr: false })
const AgentDetailDrawer = dynamic(() =>
  import('@/components/dashboard/agent-detail-drawer').then((module) => module.AgentDetailDrawer),
)

function MetricsUnavailable({ message }: { message: string }) {
  return (
    <div className="flex h-[200px] items-center justify-center rounded-aurora-2 border border-dashed border-aurora-border-strong px-6 text-center text-sm text-aurora-text-muted">
      {message}
    </div>
  )
}


/**
 * Home › Overview, the sheet over the Home map: the prototype's Home/Overview
 * head with the map hero's heartbeat, stat tiles, then the reorderable
 * telemetry and insight cards with their drill-downs.
 */
export function OverviewSheetPage() {
  const router = useRouter()
  const runtime = useOverviewRuntime()
  const phone = !useIsDesktop()
  const [chartMode, setChartMode] = useState<'servers' | 'volume' | 'outcomes' | 'errors'>('volume')
  const { data: gateways, isLoading: gatewaysLoading, error: gatewaysError, mutate: reloadGateways } = useGateways(true, false, false)
  const [activeWindow, setActiveWindow] = useState<MetricsWindow>('1h')
  // Figures drill into Activity only for a session that may open it.
  const openUsage = useMayOpenPage()('/usage') ? (query: string) => router.push(`/usage/?window=${activeWindow}&${query}`) : undefined
  const [drill, setDrill] = useState<DrillTarget | null>(null)
  const {
    data: metrics,
    error: metricsError,
    isLoading: isMetricsLoading,
    refresh: reloadMetrics,
  } = useDashboardMetrics(activeWindow)

  const serverVolume = useServerVolume(chartMode === 'servers' ? metrics : undefined)
  const live = buildLiveFleetStats(gateways ?? [])
  const metricsState = metricsLoadState(metrics, metricsError, isMetricsLoading)
  const metricsLoading = metricsState === 'loading'

  // Stamp each successful metrics load so the hero can count "updated Ns ago".
  const [metricsLoadedAt, setMetricsLoadedAt] = useState<number | null>(null)
  useEffect(() => setMetricsLoadedAt(null), [activeWindow])
  useEffect(() => {
    if (metrics) setMetricsLoadedAt(Date.now())
  }, [metrics])

  return (
    <>
      <AppHeader breadcrumbs={[{ label: 'Overview' }]} />

      <div className="orbit-page" data-overview-page>
        {/* Page head (eyebrow, title, status badge, heartbeat, window and
            refresh actions), stat tiles and fleet health. */}
        <OverviewHead
          gateways={gateways ?? []}
          serversRead={gateways ? 'ready' : gatewaysError ? 'failed' : 'loading'}
          live={live}
          metrics={metrics}
          activeWindow={activeWindow}
          onWindowChange={setActiveWindow}
          onRefresh={() => { reloadGateways(); reloadMetrics(); runtime.clients.mutate(); runtime.health.mutate(); runtime.host.mutate(); serverVolume.mutate() }}
          loadedAt={metricsLoadedAt}
          metricsStale={Boolean(metricsError)}
        >
          {/* The round map behind the sheet needs a desktop's width. */}
          {phone ? <GatewayRoute /> : null}
        </OverviewHead>

        {gatewaysError && !gateways ? (
          <OrbitBanner
            title="The server list could not be read."
            action={<OrbitButton icon={<RefreshCw />} onClick={() => void reloadGateways()}>Retry</OrbitButton>}
          >
            {getErrorMessage(gatewaysError, '')}
          </OrbitBanner>
        ) : null}
        {metricsState === 'unavailable' ? (
          <OrbitBanner title="Usage metrics aren't available on this Labby server yet." />
        ) : metricsState === 'error' ? (
          <OrbitBanner
            title="Couldn't load usage metrics for this window."
            action={<OrbitButton icon={<RefreshCw />} onClick={() => reloadMetrics()}>Retry</OrbitButton>}
          />
        ) : null}
        {metrics?.warnings?.length ? (
          <OrbitBanner title="Some of the usage numbers are missing.">{metrics.warnings.join(' ')}</OrbitBanner>
        ) : null}

        {metrics?.sampleProvenance ? <p className="hs-note orbit-muted">{metrics.sampleProvenance}</p> : null}

        {/* Two-thirds telemetry canvas and one-third insights rail; each lane
            retains its own visible reorder sequence. */}
        <ReorderableOverview cards={[
          { id: 'Chart', wide: true, content: <DashboardPanel title="Calls by server" elevation="strong" headerStyle={{ padding: '12px 18px' }} bodyStyle={{ padding: '16px 18px 12px' }} titleControl={<OverviewChartMenu value={chartMode} onChange={setChartMode} />} meta={<span className="flex items-center gap-3">{chartMode === 'servers' ? <ServerVolumeLegend names={serverVolume.data?.names ?? []} /> : metrics ? <ToolVolumeLegend data={metrics.timeseries} mode={chartMode} /> : null}{WINDOW_LABELS[activeWindow]}</span>}>
              {metrics && chartMode === 'servers' ? (
                serverVolume.error ? <ErrorNotice message="The calls by server could not be added up for this time." onRetry={() => { reloadMetrics(); serverVolume.mutate() }} /> : serverVolume.data ? <ServerVolumeChart data={serverVolume.data} onSelectBucket={openUsage && ((from, to) => openUsage(`from=${Math.round(from)}&to=${Math.round(to)}`))} /> : <div role="status" className="grid h-[232px] place-items-center text-xs text-aurora-text-muted">Loading calls by server…</div>
              ) : metrics ? (
                <ToolVolumeChart
                  data={metrics.timeseries}
                  mode={chartMode === 'servers' ? 'outcomes' : chartMode}
                  window={activeWindow}
                  onSelectBucket={openUsage && ((from, to) => openUsage(`from=${Math.round(from)}&to=${Math.round(to)}`))}
                />
              ) : metricsLoading ? (
                <Skeleton className="h-[200px] w-full" />
              ) : (
                <MetricsUnavailable message="The call history is not available." />
              )}
            </DashboardPanel> },
          { id: 'Top Tools', wide: true, content: <DashboardPanel title="Top tools" icon={<Wrench />} meta={`top_tools · ${WINDOW_LABELS[activeWindow]}`} headerStyle={{ padding: '10px 16px' }} bodyStyle={{ padding: '13px 16px' }}>
              {metrics ? (
                <TopToolsChart
                  tools={metrics.tools.top}
                  onSelect={(name) => setDrill({ type: 'tool', name })}
                />
              ) : metricsLoading ? (
                <Skeleton className="h-[200px] w-full" />
              ) : (
                <MetricsUnavailable message="The list of most used tools can’t be shown." />
              )}
            </DashboardPanel> },
          ...(metrics ? [
              { id: 'Call outcomes', content: <CallOutcomesPanel toolCalls={metrics.tool_calls} errors={metrics.errors} window={activeWindow} onSelectOutcome={openUsage && ((outcome) => openUsage(`outcome=${outcome}`))} onSelectError={openUsage && ((kind) => openUsage(`outcome=failed&error=${encodeURIComponent(kind)}`))}/> },
              { id: 'Least Used Tools', content: <LeastUsedPanel
                  tools={metrics.tools.least}
                  distinct={metrics.tools.distinct}
                  onSelect={(name) => setDrill({ type: 'tool', name })}
                /> },
              { id: 'Most Active Agents', rail: true, content: <MostActivePanel overviewMode actors={metrics.actors} window={activeWindow} actorKindsCollected={metrics.collected.actor_kinds} onSelectActor={(entry) => setDrill(actorDrillTarget(entry))}/> },
              { id: 'Most Active Servers', rail: true, content: <UpstreamsPanel upstreams={metrics.upstreams} window={activeWindow} onSelect={openUsage && ((name) => openUsage(`upstream=${encodeURIComponent(name)}`))}/> },
            ] : metricsLoading ? (
              ['Call outcomes','Least Used Tools','Most Active Agents','Most Active Servers'].map((id) => ({ id, rail: id === 'Most Active Agents' || id === 'Most Active Servers', content: <Skeleton className="h-[176px] w-full rounded-aurora-2" /> }))
            ) : (
              ['Call outcomes','Least Used Tools','Most Active Agents','Most Active Servers'].map((id) => ({ id, rail: id === 'Most Active Agents' || id === 'Most Active Servers', content: <MetricsUnavailable message="Usage insights are unavailable." /> }))
            )),
          { id: 'Connected clients', label: 'Connected apps', rail: true, content: <ConnectedClientsPanel clients={runtime.clients.data} unavailable={Boolean(runtime.clients.error)} loading={runtime.clients.isLoading} onRetry={() => runtime.clients.mutate()} /> },
          { id: 'Gateway host', label: 'This machine', rail: true, content: <GatewayHostPanel metrics={runtime.host.data} health={runtime.health.data} clients={runtime.clients.error ? undefined : runtime.clients.data} loading={runtime.host.isLoading} /> },
          { id: 'Recent servers', rail: true, content: <RecentServers gateways={gateways ?? []} loading={gatewaysLoading} error={Boolean(gatewaysError)}/> },
        ]} />
      </div>

      <ToolDetailDrawer
        tool={drill?.type === 'tool' ? drill.name : null}
        window={activeWindow}
        onClose={() => setDrill(null)}
        onDrill={setDrill}
      />
      <AgentDetailDrawer
        target={drill?.type === 'agent' ? drill : null}
        window={activeWindow}
        onClose={() => setDrill(null)}
        onDrill={setDrill}
      />
    </>
  )
}

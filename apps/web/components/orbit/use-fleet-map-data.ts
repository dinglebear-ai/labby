'use client'

import useSWR from 'swr'
import { useSyncExternalStore } from 'react'

import { fetchClientEdges } from '@/lib/api/metrics-client'
import { normalizeGatewayApiBase } from '@/lib/api/gateway-config'
import { getBrowserSessionContextIdentity, getBrowserSessionEpoch, subscribeToBrowserSession } from '@/lib/auth/session-store'
import { buildFleetModel, type FleetModel } from '@/lib/fleet/fleet-model'
import { useConnectedClients } from '@/lib/hooks/use-connected-clients'
import { useDashboardMetrics } from '@/lib/hooks/use-dashboard-metrics'
import { useGateways } from '@/lib/hooks/use-gateways'
import { joinServers, mapRead, mapReadBoth, type MapReads } from './use-gateway-map-data'

export type FleetMapData = { model: FleetModel; truncated: boolean; loading: boolean; error?: Error; reads?: MapReads; retry?: () => void }

/** Devices, agents and their per-server calls over the last hour, refreshed every 15 s. */
export function useFleetMapData(): FleetMapData {
  const epoch = useSyncExternalStore(subscribeToBrowserSession, getBrowserSessionEpoch, () => 0)
  const context = getBrowserSessionContextIdentity()
  const base = normalizeGatewayApiBase()
  const gateways = useGateways(true, false, false)
  const metrics = useDashboardMetrics('1h')
  const clients = useConnectedClients()
  const edges = useSWR(['fleet-client-edges', base, context, epoch] as const, () => fetchClientEdges('1h'), {
    refreshInterval: 15_000,
    revalidateOnFocus: true,
    refreshWhenHidden: false,
    shouldRetryOnError: false,
  })
  const servers = joinServers(gateways.data ?? [], metrics.data?.upstreams ?? [])
  return {
    model: buildFleetModel({ clients: clients.data ?? [], edges: edges.data?.edges ?? [], servers }),
    truncated: Boolean(edges.data?.truncated),
    loading: Boolean((edges.isLoading && !edges.data) || (clients.isLoading && !clients.data)),
    error: ((edges.error ?? clients.error ?? gateways.error ?? metrics.error) as Error | undefined) ?? undefined,
    reads: { servers: mapRead(gateways), calls: mapReadBoth(mapRead(edges), mapRead(metrics)), clients: mapRead(clients) },
    retry: () => {
      if (gateways.error) void gateways.mutate()
      if (metrics.error) void metrics.refresh().catch(() => {})
      if (edges.error) void edges.mutate()
      if (clients.error) void clients.mutate()
    },
  }
}

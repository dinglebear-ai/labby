'use client'

import useSWR from 'swr'
import { useSyncExternalStore } from 'react'

import { fetchClientEdges } from '@/lib/api/metrics-client'
import { normalizeGatewayApiBase } from '@/lib/api/gateway-config'
import { getBrowserSessionContextIdentity, getBrowserSessionEpoch, subscribeToBrowserSession } from '@/lib/auth/session-store'
import { buildFleetModel, type FleetModel } from '@/lib/fleet/fleet-model'
import { retryFailedRead } from '@/lib/hooks/retry-failed-read'
import { useConnectedClients } from '@/lib/hooks/use-connected-clients'
import { useDashboardMetrics } from '@/lib/hooks/use-dashboard-metrics'
import { useGateways } from '@/lib/hooks/use-gateways'
import { joinServers, mapRead, readError, staleReads, type MapRead, type MapReads } from './use-gateway-map-data'

export type FleetMapData = {
  model: FleetModel
  truncated: boolean
  loading: boolean
  error?: Error
  /** Which sources have answered; `calls` are the agents' calls. Omitted means all of them. */
  reads?: MapReads
  /** Connected client figures are from an earlier successful read. */
  clientsStale?: boolean
  /** Sources whose figures are from an earlier successful read. */
  staleReads?: Array<keyof MapReads>
  /** Calls per server come from the gateway's own totals; omitted means they are known. */
  serverCalls?: MapRead
  /** Why the agents shown come from an earlier read: the latest one failed. */
  stale?: Error
  /** Reads the sources that failed again. */
  retry?: () => void
}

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
    ...retryFailedRead,
  })
  const servers = joinServers(gateways.data ?? [], metrics.data?.upstreams ?? [])
  return {
    model: buildFleetModel({ clients: clients.data ?? [], edges: edges.data?.edges ?? [], servers }),
    truncated: Boolean(edges.data?.truncated),
    loading: Boolean((edges.isLoading && !edges.data) || (clients.isLoading && !clients.data)),
    error: readError(edges, clients, gateways, metrics),
    reads: { servers: mapRead(gateways), calls: mapRead(edges), clients: mapRead(clients) },
    clientsStale: Boolean(clients.error && clients.data !== undefined),
    staleReads: staleReads({ servers: [gateways], calls: [edges, metrics], clients: [clients] }),
    serverCalls: mapRead(metrics),
    stale: [edges, clients].find((source) => source.error && source.data)?.error as Error | undefined,
    retry: () => {
      if (gateways.error) void gateways.mutate()
      if (metrics.error) void metrics.refresh().catch(() => {})
      if (edges.error) void edges.mutate()
      if (clients.error) void clients.mutate()
    },
  }
}

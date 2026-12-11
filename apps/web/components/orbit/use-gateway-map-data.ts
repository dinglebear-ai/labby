'use client'

import { useGateways } from '@/lib/hooks/use-gateways'
import { useDashboardMetrics } from '@/lib/hooks/use-dashboard-metrics'
import { useConnectedClients } from '@/lib/hooks/use-connected-clients'
import type { Gateway, ConnectedClient } from '@/lib/types/gateway'
import type { UpstreamUsage } from '@/lib/types/metrics'
import type { MapClient, MapServer } from './gateway-map-layout'

export type SlowTool = { upstream: string; tool: string; avgMs: number }

export type GatewayMapData = {
  servers: MapServer[]
  clients: MapClient[]
  slowest: SlowTool[]
  /** Gateway-wide p50 over the window, in milliseconds. */
  p50Ms?: number
  /** Gateway views by id, for the inspector's status fields. */
  gateways: Gateway[]
  loading: boolean
  error?: Error
}

/** Join gateway runtime state to 1 h usage by server name (usage rows carry the name). */
export function joinServers(gateways: readonly Gateway[], upstreams: readonly UpstreamUsage[]): MapServer[] {
  const usage = new Map(upstreams.map((upstream) => [upstream.name, upstream]))
  return gateways.map((gateway) => {
    const row = usage.get(gateway.name)
    return {
      id: gateway.id,
      name: gateway.name,
      connected: gateway.enabled !== false && Boolean(gateway.status?.connected),
      healthy: Boolean(gateway.status?.healthy),
      calls: row?.calls ?? 0,
      failed: row?.failed ?? 0,
      ...(typeof row?.avgMs === 'number' ? { avgMs: row.avgMs } : {}),
      ...(typeof row?.p50Ms === 'number' ? { p50Ms: row.p50Ms } : {}),
    }
  })
}

/** One map node per client identity, newest observation first. */
export function clientNodes(clients: readonly ConnectedClient[]): MapClient[] {
  const byKey = new Map<string, MapClient>()
  for (const client of clients) {
    const key = [client.subject, client.client_name, client.client_version, client.authorized_client_id].join('|')
    const lastSeenAt = client.last_seen_at ?? client.connected_at
    const existing = byKey.get(key)
    const sessions = (existing?.sessions ?? 0) + 1
    if (!existing || (existing.lastSeenAt ?? '') < lastSeenAt) {
      byKey.set(key, { key, name: client.client_name ?? 'Unknown client', lastSeenAt, sessions, raw: client })
    } else {
      existing.sessions = sessions
    }
  }
  return [...byKey.values()].sort((a, b) => (b.lastSeenAt ?? '').localeCompare(a.lastSeenAt ?? ''))
}

/**
 * The gateway map shows one node per client name (the prototype's
 * "Claude Code 2"): identities with the same name merge, sessions summed,
 * newest observation kept for the inspector. The fleet map keeps identities.
 */
export function foldClientsByName(clients: readonly MapClient[]): MapClient[] {
  const byName = new Map<string, MapClient>()
  for (const client of clients) {
    const existing = byName.get(client.name)
    if (!existing) {
      byName.set(client.name, { ...client, key: `name:${client.name}`, sessions: client.sessions ?? 1 })
      continue
    }
    const newer = (client.lastSeenAt ?? '') > (existing.lastSeenAt ?? '')
    byName.set(client.name, {
      ...(newer ? { ...client, key: existing.key } : existing),
      sessions: (existing.sessions ?? 1) + (client.sessions ?? 1),
    })
  }
  return [...byName.values()].sort((a, b) => (b.lastSeenAt ?? '').localeCompare(a.lastSeenAt ?? ''))
}

/** `upstream::tool` (optionally followed by ` · qualifiers`) into its parts. */
export function parseSlowTools(rows: ReadonlyArray<{ name: string; avg_ms: number }>): SlowTool[] {
  return rows.flatMap((row) => {
    const split = row.name.indexOf('::')
    if (split <= 0) return []
    const tool = row.name.slice(split + 2).split(' · ')[0]
    return [{ upstream: row.name.slice(0, split), tool, avgMs: row.avg_ms }]
  })
}

export function useGatewayMapData(): GatewayMapData {
  // Never warm the catalog from an always-visible map: that cold-spawns every stdio server.
  const gateways = useGateways(true, false, false)
  const metrics = useDashboardMetrics('1h')
  const clients = useConnectedClients()
  const views = gateways.data ?? []
  return {
    servers: joinServers(views, metrics.data?.upstreams ?? []),
    clients: foldClientsByName(clientNodes(clients.data ?? [])),
    slowest: parseSlowTools(metrics.data?.latency.slowest ?? []),
    ...(typeof metrics.data?.latency.p50 === 'number' ? { p50Ms: metrics.data.latency.p50 } : {}),
    gateways: views,
    loading: Boolean(gateways.isLoading && !gateways.data),
    error: (gateways.error as Error | undefined) ?? undefined,
  }
}

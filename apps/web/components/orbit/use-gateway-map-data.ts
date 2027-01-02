'use client'

import { useGateways } from '@/lib/hooks/use-gateways'
import { useDashboardMetrics } from '@/lib/hooks/use-dashboard-metrics'
import { useConnectedClients } from '@/lib/hooks/use-connected-clients'
import { describeGatewayOperationalState } from '@/lib/gateway-operational-state'
import type { Gateway, ConnectedClient } from '@/lib/types/gateway'
import type { UpstreamUsage } from '@/lib/types/metrics'
import type { MapClient, MapServer } from './gateway-map-layout'

export type SlowTool = { upstream: string; tool: string; avgMs: number }

/** Whether a map source has answered: `loading` before its first answer, `failed` when that answer never came. */
export type MapRead = 'ready' | 'loading' | 'failed'

export function mapRead(source: { data?: unknown; error?: unknown }): MapRead {
  if (source.data !== undefined) return 'ready'
  return source.error ? 'failed' : 'loading'
}

/** The reason to show: a source that never answered comes before one that only failed to refresh. */
export function readError(...sources: Array<{ data?: unknown; error?: unknown }>): Error | undefined {
  const source = sources.find((candidate) => mapRead(candidate) === 'failed') ?? sources.find((candidate) => candidate.error)
  return source?.error as Error | undefined
}

/** Two sources behind one figure: it is known only when both have answered. */
export function mapReadBoth(first: MapRead, second: MapRead): MapRead {
  if (first === 'failed' || second === 'failed') return 'failed'
  return first === 'ready' ? second : first
}

/** What a map knows. Anything not `ready` is unknown, which is not the same as zero. */
export type MapReads = { servers: MapRead; calls: MapRead; clients: MapRead }

export const ALL_READ: MapReads = { servers: 'ready', calls: 'ready', clients: 'ready' }

const READ_NAMES: Record<keyof MapReads, string> = { servers: 'server list', calls: 'call counts', clients: 'connected apps' }

const SOURCES = Object.keys(READ_NAMES) as Array<keyof MapReads>

function nameList(sources: Array<keyof MapReads>): string {
  const names = sources.map((source) => READ_NAMES[source])
  return names.length > 1 ? `${names.slice(0, -1).join(', ')} and ${names[names.length - 1]}` : names[0]
}

/** One line naming every source that failed, or null when none did. */
export function unreadTitle(reads: MapReads): string | null {
  const failed = SOURCES.filter((source) => reads[source] === 'failed')
  return failed.length ? `The ${nameList(failed)} could not be read` : null
}

/** The sources that answered before and whose latest read failed. */
export function staleReads(sources: Record<keyof MapReads, Array<{ data?: unknown; error?: unknown }>>): Array<keyof MapReads> {
  return SOURCES.filter((source) => sources[source].some((read) => read.error && read.data !== undefined))
}

/** One line naming every source whose figures are from an earlier read, or null when none are. */
export function staleTitle(stale: Array<keyof MapReads>): string | null {
  if (!stale.length) return null
  const list = nameList(stale)
  return `${list[0].toUpperCase()}${list.slice(1)} ${stale.length === 1 && stale[0] === 'servers' ? 'is' : 'are'} from the last successful read.`
}

export type GatewayMapData = {
  servers: MapServer[]
  clients: MapClient[]
  slowest: SlowTool[]
  /** All recorded calls in the shown window, including calls without a current server node. */
  totalCalls?: number
  /** Recorded calls to names absent from the server list, when both reads answered. */
  unlistedServerCalls?: number
  /** Gateway-wide p50 over the window, in milliseconds. */
  p50Ms?: number
  /** Gateway views by id, for the inspector's status fields. */
  gateways: Gateway[]
  loading: boolean
  error?: Error
  /** Which sources have answered; omitted means all of them. */
  reads?: MapReads
  /** Connected client figures are from an earlier successful read. */
  clientsStale?: boolean
  /** Sources whose figures are from an earlier successful read. */
  staleReads?: Array<keyof MapReads>
  /** Reads the sources that failed again. */
  retry?: () => void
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
      // The maps follow the same rule as every list: a connected server can still need attention.
      healthy: Boolean(gateway.status) && !describeGatewayOperationalState(gateway).needsAttention,
      ...(gateway.status ? { state: describeGatewayOperationalState(gateway).label } : {}),
      calls: row?.calls ?? 0,
      failed: row?.failed ?? 0,
      ...(typeof row?.avgMs === 'number' ? { avgMs: row.avgMs } : {}),
      ...(typeof row?.p50Ms === 'number' ? { p50Ms: row.p50Ms } : {}),
    }
  })
}

/** Count observed history outside the current server list, not an inferred difference between totals. */
export function unlistedServerCalls(gateways: readonly Gateway[], upstreams: readonly UpstreamUsage[]): number {
  const names = new Set(gateways.map((gateway) => gateway.name))
  return upstreams.reduce((count, upstream) => count + (names.has(upstream.name) ? 0 : upstream.calls), 0)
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
      byKey.set(key, { key, name: client.client_name ?? 'Unknown app', lastSeenAt, sessions, raw: client })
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
    totalCalls: metrics.data?.tool_calls.total,
    ...(gateways.data && metrics.data ? { unlistedServerCalls: unlistedServerCalls(views, metrics.data.upstreams) } : {}),
    ...(typeof metrics.data?.latency.p50 === 'number' ? { p50Ms: metrics.data.latency.p50 } : {}),
    gateways: views,
    loading: Boolean(gateways.isLoading && !gateways.data),
    error: readError(gateways, clients, metrics),
    reads: { servers: mapRead(gateways), calls: mapRead(metrics), clients: mapRead(clients) },
    clientsStale: Boolean(clients.error && clients.data !== undefined),
    staleReads: staleReads({ servers: [gateways], calls: [metrics], clients: [clients] }),
    retry: () => {
      if (gateways.error) void gateways.mutate()
      if (metrics.error) void metrics.refresh().catch(() => {})
      if (clients.error) void clients.mutate()
    },
  }
}

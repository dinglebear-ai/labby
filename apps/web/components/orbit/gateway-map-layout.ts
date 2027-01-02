import type { ServerStateLabel } from '@/lib/gateway-operational-state'
import type { ConnectedClient } from '@/lib/types/gateway'
import {
  clientArc,
  core,
  donutArcs,
  latencyRings,
  orbRadius,
  orbitRadius,
  orbitScale,
  polar,
  serverAngles,
  type Point,
} from './map-geometry'

export type MapServer = { id: string; name: string; connected: boolean; healthy: boolean; state?: ServerStateLabel; calls: number; failed: number; avgMs?: number; p50Ms?: number }
/** One client identity; `sessions` counts its live connections (default 1). */
export type MapClient = { key: string; name: string; lastSeenAt?: string; sessions?: number; raw?: ConnectedClient }

export type LaidOutServer = MapServer & Point & { orbit: number; r: number; angle: number }
export type LaidOutClient = MapClient & Point

export const MAX_MAP_CLIENTS = 8
/** Past this many servers the map shows only the troubled and the busiest. */
export const MAX_MAP_SERVERS = 12

/**
 * Servers the map draws: all of them up to MAX_MAP_SERVERS; beyond that the
 * offline ones and those that need attention first, then the busiest, so a large install stays
 * readable. The rest are counted as hidden (idle in the window).
 */
export function pickMapServers<T extends { name: string; connected: boolean; healthy: boolean; calls: number }>(servers: readonly T[], max = MAX_MAP_SERVERS): { shown: T[]; hidden: number } {
  if (servers.length <= max) return { shown: [...servers], hidden: 0 }
  const troubled = servers.filter((server) => !server.connected || !server.healthy)
  const busy = servers.filter((server) => server.connected && server.healthy && server.calls > 0).sort((a, b) => b.calls - a.calls || a.name.localeCompare(b.name))
  const shown = [...troubled, ...busy].slice(0, max)
  return { shown, hidden: servers.length - shown.length }
}
/** Radius of the client arc, as in the prototype. */
export const CLIENT_ORBIT = 250

/** `drift` (degrees) turns every node about the core: the slow orbit of the live map. */
export function layoutGatewayMap(input: { servers: MapServer[]; clients: MapClient[]; width: number; height: number; coreAt?: [number, number]; reserveBottom?: number; drift?: number }): {
  core: Point
  /** Orbit scale applied to every radius so the offline ring fits the free space. */
  scale: number
  servers: LaidOutServer[]
  /** Servers left off the map (idle in the window) when there are many. */
  hidden: number
  clients: LaidOutClient[]
  overflow: number
  rings: ReturnType<typeof latencyRings>
  donut: ReturnType<typeof donutArcs>
} {
  const center = core(input.width, input.height, input.coreAt?.[0], input.coreAt?.[1])
  const scale = orbitScale(input.height, center.y, input.reserveBottom ?? 90)
  const { shown: shownServers, hidden } = pickMapServers(input.servers)
  const angles = serverAngles(shownServers.map((server) => server.name))
  const maxCalls = input.servers.reduce((max, server) => Math.max(max, server.calls), 0)
  const servers = [...shownServers]
    .sort((a, b) => a.name.localeCompare(b.name))
    .map((server) => {
      const angle = (angles.get(server.name) ?? 0) + (input.drift ?? 0)
      const orbit = orbitRadius(server.avgMs, server.connected) * scale
      return { ...server, ...polar(center, orbit, angle), orbit, angle, r: orbRadius(server.calls, maxCalls) }
    })
  const shown = input.clients.slice(0, MAX_MAP_CLIENTS)
  const positions = clientArc(shown.length, center, CLIENT_ORBIT * scale, input.drift ?? 0)
  return {
    core: center,
    scale,
    servers,
    hidden,
    clients: shown.map((client, index) => ({ ...client, ...positions[index] })),
    overflow: Math.max(0, input.clients.length - shown.length),
    rings: latencyRings().map((ring) => ({ ...ring, r: ring.r * scale })),
    donut: donutArcs(input.servers.map((server) => ({ id: server.id, calls: server.calls }))),
  }
}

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

export type MapServer = { id: string; name: string; connected: boolean; healthy: boolean; calls: number; failed: number; avgMs?: number; p50Ms?: number }
/** One client identity; `sessions` counts its live connections (default 1). */
export type MapClient = { key: string; name: string; lastSeenAt?: string; sessions?: number; raw?: ConnectedClient }

export type LaidOutServer = MapServer & Point & { orbit: number; r: number; angle: number }
export type LaidOutClient = MapClient & Point

export const MAX_MAP_CLIENTS = 8
/** Radius of the client arc, as in the prototype. */
export const CLIENT_ORBIT = 250

/** `drift` (degrees) turns every node about the core: the slow orbit of the live map. */
export function layoutGatewayMap(input: { servers: MapServer[]; clients: MapClient[]; width: number; height: number; coreAt?: [number, number]; reserveBottom?: number; drift?: number }): {
  core: Point
  /** Orbit scale applied to every radius so the offline ring fits the free space. */
  scale: number
  servers: LaidOutServer[]
  clients: LaidOutClient[]
  overflow: number
  rings: ReturnType<typeof latencyRings>
  donut: ReturnType<typeof donutArcs>
} {
  const center = core(input.width, input.height, input.coreAt?.[0], input.coreAt?.[1])
  const scale = orbitScale(input.height, center.y, input.reserveBottom ?? 90)
  const angles = serverAngles(input.servers.map((server) => server.name))
  const maxCalls = input.servers.reduce((max, server) => Math.max(max, server.calls), 0)
  const servers = [...input.servers]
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
    clients: shown.map((client, index) => ({ ...client, ...positions[index] })),
    overflow: Math.max(0, input.clients.length - shown.length),
    rings: latencyRings().map((ring) => ({ ...ring, r: ring.r * scale })),
    donut: donutArcs(servers.map((server) => ({ id: server.id, calls: server.calls }))),
  }
}

import {
  column,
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

export type MapServer = { id: string; name: string; connected: boolean; healthy: boolean; calls: number; failed: number; avgMs?: number }
export type MapClient = { key: string; name: string; lastSeenAt?: string }

export type LaidOutServer = MapServer & Point & { orbit: number; r: number; angle: number }
export type LaidOutClient = MapClient & Point

export const MAX_MAP_CLIENTS = 8

export function layoutGatewayMap(input: { servers: MapServer[]; clients: MapClient[]; width: number; height: number; coreAt?: [number, number]; reserveBottom?: number }): {
  core: Point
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
      const angle = angles.get(server.name) ?? 0
      const orbit = orbitRadius(server.avgMs, server.connected) * scale
      return { ...server, ...polar(center, orbit, angle), orbit, angle, r: orbRadius(server.calls, maxCalls) }
    })
  const shown = input.clients.slice(0, MAX_MAP_CLIENTS)
  const positions = column(shown.length, center.x - (input.width > 0 ? input.width * 0.2 : 0), center.y, 64)
  return {
    core: center,
    servers,
    clients: shown.map((client, index) => ({ ...client, ...positions[index] })),
    overflow: Math.max(0, input.clients.length - shown.length),
    rings: latencyRings().map((ring) => ({ ...ring, r: ring.r * scale })),
    donut: donutArcs(servers.map((server) => ({ id: server.id, calls: server.calls }))),
  }
}

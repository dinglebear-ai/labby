'use client'

import * as React from 'react'
import Link from 'next/link'

import { useOptionalConsoleShell } from '@/components/console/console-shell-context'
import { layoutGatewayMap, type LaidOutServer } from './gateway-map-layout'
import { DONUT_RADIUS, RING_LABEL_ANGLE, arcPath, curvePath, polar } from './map-geometry'
import { ServerInspector } from './map-inspector'
import type { GatewayMapData } from './use-gateway-map-data'
import { useMapSize } from './use-map-size'
import { CoreHeartbeat } from './orbit-backdrop'

export const DONUT_COLORS = [
  'var(--aurora-accent-primary)',
  'var(--aurora-accent-strong)',
  'var(--aurora-accent-deep)',
  'var(--aurora-accent-pink)',
  'var(--aurora-success)',
]

export function serverTone(server: { connected: boolean; healthy: boolean }): 'ok' | 'warn' | 'off' {
  if (!server.connected) return 'off'
  return server.healthy ? 'ok' : 'warn'
}

export function serverLabel(server: { name: string; calls: number; avgMs?: number; connected: boolean }): string {
  if (!server.connected) return `${server.name}, offline`
  const latency = typeof server.avgMs === 'number' ? `, ${server.avgMs} ms` : ''
  return `${server.name}, ${server.calls} calls${latency}`
}

/** Servers whose call count rose since the previous render, for arrival ripples. */
function useArrivals(servers: ReadonlyArray<{ id: string; calls: number }>): Set<string> {
  const previous = React.useRef(new Map<string, number>())
  const arrivals = new Set<string>()
  for (const server of servers) {
    const before = previous.current.get(server.id)
    if (before !== undefined && server.calls > before) arrivals.add(server.id)
  }
  React.useEffect(() => {
    previous.current = new Map(servers.map((server) => [server.id, server.calls]))
  })
  return arrivals
}

/**
 * Home's live gateway map: observed clients on the left, the gateway core, and
 * upstream servers in orbit — radius by latency, orb size by traffic, a
 * traffic-share donut round the core, and a ripple when calls arrive.
 */
export function GatewayMap({
  data,
  width,
  height,
  labels = 'latency',
  clientCounts,
  hero = true,
  coreAt,
  reserveBottom,
}: {
  data: GatewayMapData
  width?: number
  height?: number
  /** `rate` labels servers with calls per hour (Activity) instead of latency. */
  labels?: 'latency' | 'rate'
  /** Calls per client name in the shown slice, drawn beside the client label. */
  clientCounts?: ReadonlyMap<string, number>
  hero?: boolean
  /** Core position as fractions of the map (Activity lifts it above its timeline). */
  coreAt?: [number, number]
  /** Pixels kept clear at the bottom, e.g. for the Activity timeline. */
  reserveBottom?: number
}) {
  const [ref, measured] = useMapSize()
  const mapWidth = width ?? measured.width
  const mapHeight = height ?? measured.height
  const shell = useOptionalConsoleShell()
  const [selected, setSelected] = React.useState<string | null>(null)
  const [hovered, setHovered] = React.useState<string | null>(null)
  const layout = React.useMemo(
    () => layoutGatewayMap({ servers: data.servers, clients: data.clients, width: mapWidth, height: mapHeight, coreAt, reserveBottom }),
    [data.servers, data.clients, mapWidth, mapHeight, coreAt, reserveBottom],
  )
  const arrivals = useArrivals(data.servers)
  const total = data.servers.reduce((sum, server) => sum + server.calls, 0)
  const focus = hovered ?? selected
  const moons = focus ? data.slowest.filter((tool) => tool.upstream === layout.servers.find((server) => server.id === focus)?.name).slice(0, 3) : []
  const focusServer = layout.servers.find((server) => server.id === focus)

  const select = (server: LaidOutServer) => {
    const next = selected === server.id ? null : server.id
    setSelected(next)
    shell?.setInspector(next ? <ServerInspector id={server.id} onClose={() => { setSelected(null); shell.setInspector(null) }} /> : null)
  }

  return (
    <div ref={ref} className="orbit-map" data-orbit-map="gateway">
      <svg className="orbit-map-svg" width={mapWidth} height={mapHeight} aria-hidden="true">
        {layout.rings.map((ring) => {
          const label = polar(layout.core, ring.r, RING_LABEL_ANGLE)
          return (
            <g key={ring.ms}>
              <circle cx={layout.core.x} cy={layout.core.y} r={ring.r} className="orbit-ring" />
              <text x={label.x} y={label.y} className="orbit-ring-label">{ring.label}</text>
            </g>
          )
        })}
        {layout.clients.map((client) => (
          <path key={client.key} d={curvePath(client, layout.core)} className="orbit-edge client flow" />
        ))}
        {layout.servers.map((server) => (
          <path key={server.id} d={curvePath(layout.core, server)} className={`orbit-edge ${serverTone(server)}${server.connected ? ' flow' : ''}`} data-dim={focus && focus !== server.id ? '1' : undefined} />
        ))}
        {layout.donut.map((arc, index) => (
          <path key={arc.id} d={arcPath(layout.core, DONUT_RADIUS, arc.start, arc.end)} className="orbit-donut" style={{ stroke: DONUT_COLORS[index % DONUT_COLORS.length] }} />
        ))}
      </svg>

      <CoreHeartbeat x={layout.core.x} y={layout.core.y} />
      <div className="orbit-core" style={{ left: layout.core.x, top: layout.core.y }}>
        <span className="orbit-core-dot" />
        <span className="orbit-core-label">labby-gateway</span>
      </div>

      {layout.clients.map((client) => (
        <span key={client.key} data-client className="orbit-node sans" style={{ left: client.x, top: client.y }}>
          <span className="orbit-orb agent" style={{ width: 14, height: 14 }} aria-hidden="true" />
          {client.name}
          {clientCounts ? <small>{clientCounts.get(client.name) ?? 0}</small> : null}
        </span>
      ))}
      {layout.overflow > 0 && layout.clients.length ? (
        <span className="orbit-node sans" style={{ left: layout.clients[layout.clients.length - 1].x, top: layout.clients[layout.clients.length - 1].y + 52 }}>
          +{layout.overflow} more
        </span>
      ) : null}

      {layout.servers.map((server) => {
        const tone = serverTone(server)
        const size = server.r * 2
        return (
          <button
            key={server.id}
            type="button"
            data-server={server.id}
            aria-label={serverLabel(server)}
            aria-pressed={selected === server.id}
            data-dim={focus && focus !== server.id ? '1' : undefined}
            className={`orbit-node ${tone}`}
            style={{ left: server.x, top: server.y }}
            onClick={() => select(server)}
            onMouseEnter={() => setHovered(server.id)}
            onMouseLeave={() => setHovered(null)}
            onFocus={() => setHovered(server.id)}
            onBlur={() => setHovered(null)}
          >
            <span className={`orbit-orb ${tone}`} style={{ width: size, height: size }}>
              {arrivals.has(server.id) ? <span key={server.calls} className="orbit-ripple" data-ripple /> : null}
            </span>
            {server.name}
            <small>{labels === 'rate' ? `${server.calls}/h` : server.connected ? (typeof server.avgMs === 'number' ? `${server.avgMs} ms` : `${server.calls} calls`) : 'offline'}</small>
          </button>
        )
      })}

      {focusServer && moons.length ? (
        <div className="orbit-moon" style={{ left: focusServer.x + 24, top: focusServer.y + 22 }}>
          <small>SLOWEST TOOLS</small>
          {moons.map((moon) => (
            <span key={moon.tool}>{moon.tool} <small>{moon.avgMs} ms</small></span>
          ))}
        </div>
      ) : null}

      {!data.loading && data.servers.length === 0 ? (
        <div className="orbit-map-empty">
          <strong>No servers configured</strong>
          <Link href="/gateways">Add a server</Link>
        </div>
      ) : null}

      {hero ? (
        <div className="orbit-hero" aria-live="polite">
          <span className="orbit-hero-num" key={total}>{total.toLocaleString()}</span>
          <span className="orbit-hero-meta">calls in the last hour · {data.servers.filter((server) => server.connected).length}/{data.servers.length} servers connected</span>
        </div>
      ) : null}
      <span className="orbit-map-hint">Bigger = busier · closer = faster · click anything to trace it</span>
    </div>
  )
}

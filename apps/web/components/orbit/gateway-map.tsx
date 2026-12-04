'use client'

import * as React from 'react'
import Link from 'next/link'

import { useOptionalConsoleShell } from '@/components/console/console-shell-context'
import { layoutGatewayMap, type LaidOutServer } from './gateway-map-layout'
import { DONUT_RADIUS, RING_LABEL_ANGLE, curvePath, edgeWidth, formatLatency, polar } from './map-geometry'
import { ServerInspector } from './map-inspector'
import type { GatewayMapData } from './use-gateway-map-data'
import { useMapSize } from './use-map-size'
import { CoreHeartbeat } from './orbit-backdrop'

/** The prototype's donut palette, one colour per server in name order. */
export const DONUT_COLORS = ['#29b6f6', '#67cbfa', '#7dd3c7', '#1c7fac', '#4dd0e1', '#a5e8df', '#c6a36b', '#c78490']

/** Outer dashed ring the satellite dot rides, and the counter-spinning inner ring. */
const SPIN_RING = 392
const INNER_RING = 190

/** An attention card stacked on the map, under the page pills. */
export type MapNote = { id: string; title: string; meta: string; tone: 'error' | 'warn' | 'accent' | 'pink'; href: string }

export function serverTone(server: { connected: boolean; healthy: boolean }): 'ok' | 'warn' | 'off' {
  if (!server.connected) return 'off'
  return server.healthy ? 'ok' : 'warn'
}

/** Latency shown on a server: its p50, else its mean. */
export function serverLatency(server: { avgMs?: number; p50Ms?: number }): number | undefined {
  return typeof server.p50Ms === 'number' ? server.p50Ms : server.avgMs
}

export function serverLabel(server: { name: string; calls: number; avgMs?: number; p50Ms?: number; connected: boolean }): string {
  if (!server.connected) return `${server.name}, offline`
  const latency = serverLatency(server)
  return `${server.name}, ${server.calls} calls${typeof latency === 'number' ? `, ${formatLatency(latency)}` : ''}`
}

/** Calls per minute over the one-hour window, one decimal below ten. */
export function callsPerMinute(callsInHour: number): string {
  const perMinute = callsInHour > 0 ? callsInHour / 60 : 0
  return perMinute < 10 ? String(Number(perMinute.toFixed(1))) : String(Math.round(perMinute))
}

/** Packet timing from the prototype: steady servers 1.5–2.1 s staggered, degraded ones 4 s. */
function serverPacket(index: number, tone: 'ok' | 'warn' | 'off') {
  return { dur: tone === 'warn' ? 4 : 1.5 + (index % 3) * 0.3, begin: index * 0.27 }
}

/** A per-instance id for the map's SVG glow filter. */
export function useGlowId(): string {
  return `orbit-glow-${React.useId().replace(/[^A-Za-z0-9_-]/g, '')}`
}

/** The core's backdrop: glow filter and gradient, the core glow, the dashed
 *  outer ring with its riding dot (60 s) and the counter-spinning inner ring. */
export function MapCoreBackdrop({ glow, core, scale, ringRadius = SPIN_RING }: { glow: string; core: { x: number; y: number }; scale: number; ringRadius?: number }) {
  const { x, y } = core
  return (
    <>
      <defs>
        <filter id={glow} x="-30%" y="-30%" width="160%" height="160%">
          <feGaussianBlur stdDeviation="4" result="blur" />
          <feMerge><feMergeNode in="blur" /><feMergeNode in="SourceGraphic" /></feMerge>
        </filter>
        <radialGradient id={`${glow}-core`} cx="50%" cy="50%" r="50%">
          <stop offset="0%" stopColor="#29b6f6" stopOpacity=".5" />
          <stop offset="100%" stopColor="#29b6f6" stopOpacity="0" />
        </radialGradient>
      </defs>
      <circle cx={x} cy={y} r={160} fill={`url(#${glow}-core)`} />
      <g className="orbit-spin">
        <circle cx={x} cy={y} r={ringRadius * scale} className="orbit-spin-ring" />
        <circle cx={x + ringRadius * scale} cy={y} r={3.5} className="orbit-spin-dot" filter={`url(#${glow})`} />
      </g>
      <g className="orbit-spin rev">
        <circle cx={x} cy={y} r={INNER_RING * scale} className="orbit-inner-ring" />
        <circle cx={x - 95 * scale} cy={y + 165 * scale} r={2.5} className="orbit-inner-dot" />
      </g>
    </>
  )
}

/** The traffic donut (140 s spin), the core disc and the Labby mark. */
export function MapCoreDisc({
  glow,
  core,
  arcs,
  colorOf,
  emphasized,
}: {
  glow: string
  core: { x: number; y: number }
  arcs: ReadonlyArray<{ id: string; start: number; end: number }>
  colorOf: (id: string, index: number) => string
  /** Arc ids drawn heavier; when any are given the rest fade. */
  emphasized?: ReadonlySet<string>
}) {
  const circumference = 2 * Math.PI * DONUT_RADIUS
  let offset = 0
  return (
    <>
      <g transform={`translate(${core.x} ${core.y}) rotate(-90)`}>
        <g className="orbit-spin slow">
          <circle r={DONUT_RADIUS} className="orbit-donut-track" />
          {arcs.map((arc, index) => {
            const share = ((arc.end - arc.start) / (Math.PI * 2)) * circumference
            const length = Math.max(1, share - 3)
            const start = offset
            offset += share
            const on = !emphasized?.size || emphasized.has(arc.id)
            return (
              <circle
                key={arc.id}
                r={DONUT_RADIUS}
                className="orbit-donut"
                stroke={colorOf(arc.id, index)}
                strokeWidth={emphasized?.has(arc.id) ? 8 : 4}
                strokeOpacity={on ? 0.95 : 0.3}
                strokeDasharray={`${length.toFixed(1)} ${(circumference - length).toFixed(1)}`}
                strokeDashoffset={(-start).toFixed(1)}
                filter={`url(#${glow})`}
              />
            )
          })}
        </g>
      </g>
      <circle cx={core.x} cy={core.y} r={42} className="orbit-core-disc" filter={`url(#${glow})`} />
      <g transform={`translate(${core.x - 22} ${core.y - 23}) scale(.92)`}>
        <path d="M8 13L24 7L40 13L24 19Z" fill="#24536c" />
        <path d="M8 21L24 15L40 21L24 27Z" fill="#1c7fac" />
        <path d="M8 29L24 23L40 29L24 35Z" fill="#29b6f6" />
        <path d="M8 37L24 31L40 37L24 43Z" fill="#67cbfa" />
      </g>
    </>
  )
}

/** A packet riding an edge path. */
export function MapParticle({ path, tone, kind, dur, begin, r = 3, glow }: { path: string; tone: string; kind: string; dur: number; begin: number; r?: number; glow: string }) {
  return (
    <circle r={r} className={`orbit-particle ${tone}`} filter={`url(#${glow})`} data-particle={kind}>
      <animateMotion dur={`${dur}s`} begin={`${begin}s`} repeatCount="indefinite" path={path} />
    </circle>
  )
}

/**
 * Home's live gateway map, drawn as the Orbit prototype draws it: observed
 * clients on an arc to the left, the gateway core with its spinning rings and
 * traffic donut, and upstream servers in orbit (radius by latency, orb and
 * edge weight by traffic) with packets travelling every live edge.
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
  notes,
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
  /** Attention cards stacked under the page pills (Home only). */
  notes?: readonly MapNote[]
}) {
  const [ref, measured] = useMapSize()
  const mapWidth = width ?? measured.width
  const mapHeight = height ?? measured.height
  const shell = useOptionalConsoleShell()
  const [selected, setSelected] = React.useState<string | null>(null)
  const [hovered, setHovered] = React.useState<string | null>(null)
  const glow = useGlowId()
  const layout = React.useMemo(
    () => layoutGatewayMap({ servers: data.servers, clients: data.clients, width: mapWidth, height: mapHeight, coreAt, reserveBottom }),
    [data.servers, data.clients, mapWidth, mapHeight, coreAt, reserveBottom],
  )
  const total = data.servers.reduce((sum, server) => sum + server.calls, 0)
  const maxCalls = data.servers.reduce((max, server) => Math.max(max, server.calls), 0)
  const healthy = data.servers.filter((server) => serverTone(server) === 'ok').length
  const scale = layout.scale
  const focus = hovered ?? selected
  const moons = focus ? data.slowest.filter((tool) => tool.upstream === layout.servers.find((server) => server.id === focus)?.name).slice(0, 3) : []
  const focusServer = layout.servers.find((server) => server.id === focus)
  const { x: cx, y: cy } = layout.core

  const select = (server: LaidOutServer) => {
    const next = selected === server.id ? null : server.id
    setSelected(next)
    shell?.setInspector(next ? <ServerInspector id={server.id} onClose={() => { setSelected(null); shell.setInspector(null) }} /> : null)
  }

  return (
    <div ref={ref} className="orbit-map" data-orbit-map="gateway">
      <svg className="orbit-map-svg" width={mapWidth} height={mapHeight} aria-hidden="true">
        <MapCoreBackdrop glow={glow} core={layout.core} scale={scale} />
        {layout.rings.map((ring) => (
          <circle key={ring.ms} cx={cx} cy={cy} r={ring.r} className="orbit-ring" />
        ))}

        <g filter={`url(#${glow})`}>
          {layout.clients.map((client) => (
            <path key={client.key} d={curvePath(client, layout.core)} className="orbit-edge client" style={{ strokeWidth: 1.2 + (client.sessions ?? 1) * 0.6 }} data-dim={focus ? '1' : undefined} />
          ))}
          {layout.servers.map((server) => (
            <path
              key={server.id}
              d={curvePath(layout.core, server)}
              className={`orbit-edge ${serverTone(server)}`}
              style={{ strokeWidth: selected === server.id ? 2.8 : edgeWidth(server.calls, maxCalls) }}
              data-dim={focus && focus !== server.id ? '1' : undefined}
            />
          ))}
        </g>

        {layout.clients.flatMap((client, index) => Array.from({ length: client.sessions ?? 1 }, (_, session) => (
          <MapParticle key={`${client.key}-${session}`} path={curvePath(client, layout.core)} tone="client" kind="client" r={3.5} dur={1.3 + index * 0.3} begin={index * 0.4 + session * 0.65} glow={glow} />
        )))}
        {layout.servers.map((server, index) => {
          const tone = serverTone(server)
          if (tone === 'off') return null
          const packet = serverPacket(index, tone)
          return <MapParticle key={server.id} path={curvePath(layout.core, server)} tone={tone} kind="server" dur={packet.dur} begin={packet.begin} glow={glow} />
        })}

        <MapCoreDisc
          glow={glow}
          core={layout.core}
          arcs={layout.donut}
          colorOf={(id) => DONUT_COLORS[Math.max(0, layout.servers.findIndex((server) => server.id === id)) % DONUT_COLORS.length]}
          emphasized={selected ? new Set([selected]) : undefined}
        />
      </svg>

      <CoreHeartbeat x={cx} y={cy} />
      <span className="orbit-core-label" style={{ left: cx, top: cy + 66 }}>labby-gateway</span>
      <span className="orbit-core-meta" data-core-meta style={{ left: cx, top: cy + 82 }}>
        {callsPerMinute(total)} calls/min{typeof data.p50Ms === 'number' ? ` · p50 ${formatLatency(data.p50Ms)}` : ''}
      </span>
      {layout.rings.map((ring) => {
        const label = polar(layout.core, ring.r, RING_LABEL_ANGLE)
        return <span key={ring.ms} className="orbit-ring-label" style={{ left: label.x, top: label.y - 6 }}>{ring.label}</span>
      })}

      {layout.clients.map((client) => {
        const size = 9 + (client.sessions ?? 1) * 3
        return (
          <span key={client.key} data-client className="orbit-node sans" style={{ left: client.x, top: client.y }} data-dim={focus ? '1' : undefined}>
            <span className="orbit-orb agent" style={{ width: size, height: size }} aria-hidden="true" />
            {client.name}
            <small>{clientCounts ? clientCounts.get(client.name) ?? 0 : client.sessions ?? 1}</small>
          </span>
        )
      })}
      {layout.overflow > 0 && layout.clients.length ? (
        <span className="orbit-node sans" style={{ left: layout.clients[layout.clients.length - 1].x, top: layout.clients[layout.clients.length - 1].y + 52 }}>
          +{layout.overflow} more
        </span>
      ) : null}

      {layout.servers.map((server, index) => {
        const tone = serverTone(server)
        const size = server.r * 2
        const packet = serverPacket(index, tone)
        const latency = serverLatency(server)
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
              <span
                className={`orbit-ripple ${tone}`}
                data-ripple
                style={tone === 'off' ? { animationDuration: '3s' } : { animationDuration: `${packet.dur}s`, animationDelay: `${packet.begin}s` }}
              />
            </span>
            {server.name}
            <small>{labels === 'rate' ? `${server.calls}/h` : !server.connected ? 'offline' : typeof latency === 'number' ? formatLatency(latency) : `${server.calls} calls`}</small>
          </button>
        )
      })}

      {focusServer && moons.length ? (
        <div className="orbit-moon" style={{ left: focusServer.x + 24, top: focusServer.y + 22 }}>
          <small>SLOWEST TOOLS</small>
          {moons.map((moon) => (
            <span key={moon.tool}>{moon.tool} <small>{formatLatency(moon.avgMs)}</small></span>
          ))}
        </div>
      ) : null}

      {notes?.length ? (
        <div className="orbit-map-notes">
          {notes.map((note) => (
            <Link key={note.id} href={note.href} className="orbit-glass orbit-map-note" data-map-note={note.id}>
              <span className={`orbit-map-note-dot ${note.tone}`} aria-hidden="true" />
              <span className="orbit-map-note-text"><b>{note.title}</b><span>{note.meta}</span></span>
            </Link>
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
          <span className="orbit-hero-meta">
            calls in the last hour · {healthy} of {data.servers.length} servers healthy · {callsPerMinute(total)}/min
          </span>
        </div>
      ) : null}
      <span className="orbit-map-hint">Closer = faster · bigger = busier · click any node</span>
    </div>
  )
}

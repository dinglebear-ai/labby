'use client'

import type { ServerStateLabel } from '@/lib/gateway-operational-state'
import * as React from 'react'
import Link from 'next/link'
import { useSearchParams } from 'next/navigation'
import useSWR from 'swr'

import { fetchServerUsage } from '@/lib/api/metrics-client'

import { useMayOpenPage } from '@/components/auth/page-access'
import { useOptionalConsoleShell } from '@/components/console/console-shell-context'
import { layoutGatewayMap, type LaidOutServer } from './gateway-map-layout'
import { DONUT_RADIUS, ORBIT_OFFLINE, RING_LABEL_ANGLE, curvePath, edgeWidth, formatLatency, mapZoom, polar } from './map-geometry'
import { ClientInspector, CoreInspector, ServerInspector } from './map-inspector'
import { ClientLogo } from './client-logo'
import { clientLogoSlug } from './client-logo-slug'
import { ALL_READ, staleTitle, unreadTitle, type GatewayMapData, type MapReads } from './use-gateway-map-data'
import { useMapSize } from './use-map-size'
import { useOrbitDrift } from './use-orbit-drift'
import { CoreHeartbeat } from './orbit-backdrop'

/** The prototype's donut palette, one colour per server in name order. */
export const DONUT_COLORS = ['#29b6f6', '#67cbfa', '#7dd3c7', '#2f7fb5', '#4dd0e1', '#a5e8df', '#e8c66b', '#ff8f7a']

/** Outer dashed ring the satellite dot rides, and the counter-spinning inner ring. */
const SPIN_RING = 392
const INNER_RING = 190

/** An attention card stacked on the map, under the page pills. */
export type MapNote = {
  id: string
  title: string
  meta: string
  tone: 'error' | 'warn' | 'accent' | 'pink'
  href: string
  /** A server note selects that server on the map instead of navigating. */
  serverId?: string
}

/** The word for a server's state, as every list says it. */
export function serverWord(server: { connected: boolean; healthy?: boolean; state?: ServerStateLabel }): ServerStateLabel {
  return server.state ?? (!server.connected ? 'Offline' : server.healthy === false ? 'Needs attention' : 'Connected')
}

/** `off` has no connection, and `out` has none because nobody wants one: turned off, or not checked yet. */
export function serverTone(server: { connected: boolean; healthy: boolean; state?: ServerStateLabel }): 'ok' | 'warn' | 'off' | 'out' {
  if (server.state === 'Off' || server.state === 'Not checked') return 'out'
  if (!server.connected) return 'off'
  return server.healthy ? 'ok' : 'warn'
}

/** Latency shown on a server: its p50, else its mean. */
export function serverLatency(server: { avgMs?: number; p50Ms?: number }): number | undefined {
  return typeof server.p50Ms === 'number' ? server.p50Ms : server.avgMs
}

export function serverLabel(server: { name: string; calls: number; avgMs?: number; p50Ms?: number; connected: boolean; healthy?: boolean; state?: ServerStateLabel }, callsKnown = true): string {
  const word = serverWord(server)
  if (!server.connected) return `${server.name}, ${word.toLowerCase()}`
  const state = word === 'Connected' ? '' : `, ${word.toLowerCase()}`
  if (!callsKnown) return `${server.name}${state}, call count unknown`
  const latency = serverLatency(server)
  return `${server.name}${state}, ${server.calls} ${server.calls === 1 ? 'call' : 'calls'}${typeof latency === 'number' ? `, ${formatLatency(latency)}` : ''}`
}

/** Calls per minute over the one-hour window, one decimal below ten. */
export function callsPerMinute(callsInHour: number): string {
  const perMinute = callsInHour > 0 ? callsInHour / 60 : 0
  return perMinute < 10 ? String(Number(perMinute.toFixed(1))) : String(Math.round(perMinute))
}

/**
 * Names what the map could not read, or shows from an earlier read, and offers a retry. It takes the empty
 * state's place while the server list is missing, else a corner of the map.
 */
export function MapReadNotice({ reads, error, onRetry, corner, stale = [] }: { reads: MapReads; error?: Error; onRetry?: () => void; corner: boolean; stale?: Array<keyof MapReads> }) {
  const title = unreadTitle(reads)
  const old = staleTitle(stale)
  if (!title && !old) return null
  return (
    <div className={`orbit-map-empty orbit-map-unread${corner ? ' corner' : ''}`} role="alert">
      <strong>{title ?? old}</strong>
      {title && old ? <span>{old}</span> : null}
      {error?.message ? <span>{error.message}</span> : null}
      {onRetry ? <button type="button" data-visible-label className="orbit-btn orbit-btn-sm orbit-btn-outline" onClick={onRetry}>Retry</button> : null}
    </div>
  )
}

/** Packet timing from the prototype: steady servers 1.5–2.1 s staggered, ones that need attention 4 s. */
function serverPacket(index: number, tone: ReturnType<typeof serverTone>) {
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
      <g transform={`translate(${core.x - 24} ${core.y - 24}) scale(.75)`} fill="none" strokeWidth={10} strokeLinecap="round" strokeLinejoin="round">
        <path d="M14 25v14a11 11 0 0 0 11 11h14" stroke="#eaf6fc" />
        <path d="M25 14h14a11 11 0 0 1 11 11v14" stroke="#29b6f6" />
        <circle cx={32} cy={32} r={7.5} fill="#f9a8c4" />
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
  hint = true,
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
  /** The "Closer = faster" legend; Activity hides it, as the prototype does. */
  hint?: boolean
}) {
  const [ref, measured] = useMapSize()
  // The drawing lays out on a canvas at least the prototype's 1440×900 and
  // scales down to fit, so a small window zooms out instead of crowding.
  const zoom = mapZoom(width ?? measured.width, height ?? measured.height)
  const mapWidth = (width ?? measured.width) / zoom
  const mapHeight = (height ?? measured.height) / zoom
  const shell = useOptionalConsoleShell()
  const mayOpen = useMayOpenPage()
  const [selected, setSelected] = React.useState<string | null>(null)
  const [hovered, setHovered] = React.useState<string | null>(null)
  /** The pointer is on a client or the core: hold the orbit so it is easy to click. */
  const [holding, setHolding] = React.useState(false)
  // Escape closes the inspector in the shell; the node it described is let go with it.
  const closed = shell !== null && !shell.inspector
  React.useEffect(() => { if (closed) setSelected(null) }, [closed])
  const glow = useGlowId()
  const drift = useOrbitDrift(Boolean(hovered ?? selected) || holding)
  const layout = React.useMemo(
    () => layoutGatewayMap({ servers: data.servers, clients: data.clients, width: mapWidth, height: mapHeight, coreAt, reserveBottom: reserveBottom === undefined ? undefined : reserveBottom / zoom, drift }),
    [data.servers, data.clients, mapWidth, mapHeight, coreAt, reserveBottom, zoom, drift],
  )
  const reads = data.reads ?? ALL_READ
  const callsKnown = reads.servers === 'ready' && reads.calls === 'ready'
  const total = data.totalCalls ?? data.servers.reduce((sum, server) => sum + server.calls, 0)
  // The gateway's own total does not depend on the server list, as the sum over it does.
  const totalKnown = reads.calls === 'ready' && (data.totalCalls !== undefined || reads.servers === 'ready')
  const maxCalls = data.servers.reduce((max, server) => Math.max(max, server.calls), 0)
  const healthy = data.servers.filter((server) => serverTone(server) === 'ok').length
  const scale = layout.scale
  const focus = hovered ?? selected
  // A selected server wears the prototype's moons: a spinning ring and its most-called tools.
  const moonServer = layout.servers.find((server) => server.id === selected)
  const moonUsage = useSWR(moonServer ? ['orbit-server-usage', moonServer.name] : null, () => fetchServerUsage(moonServer!.name), { revalidateOnFocus: false, shouldRetryOnError: false })
  const moons = moonUsage.data?.top ?? []
  const { x: cx, y: cy } = layout.core

  /** Selection keys: a server id, `core`, or `client:<key>`. Selecting again closes the inspector. */
  const open = (key: string, inspector: (close: () => void) => React.ReactNode) => {
    const next = selected === key ? null : key
    const close = () => { setSelected(null); shell?.setInspector(null) }
    setSelected(next)
    shell?.setInspector(next ? inspector(close) : null)
  }
  const select = (server: LaidOutServer) => open(server.id, (close) => <ServerInspector id={server.id} onClose={close} />)

  // `/?server=<id or name>` (palette, bell, notes elsewhere) opens that server on the map.
  const wanted = useSearchParams()?.get('server') ?? null
  const serverCount = layout.servers.length
  React.useEffect(() => {
    if (!wanted) return
    const server = layout.servers.find((candidate) => candidate.id === wanted || candidate.name === wanted)
    if (!server || selected === server.id) return
    // The shell clears the inspector after every route change, and its effect
    // runs after this one, so select on the next tick.
    const timer = window.setTimeout(() => select(server), 0)
    return () => window.clearTimeout(timer)
    // Only a new link (or the server arriving) re-selects; later clicks stay the operator's.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [wanted, serverCount])

  return (
    <div ref={ref} className="orbit-map" data-orbit-map="gateway">
      <div
        className="orbit-map-canvas"
        style={{
          width: mapWidth,
          height: mapHeight,
          // The prototype slides the map 60px left for the inspector, and right
          // (to the centre of what is left) while Phoenix is docked on the left.
          transform: `translateX(${((shell?.phoenixDocked ? 220 : 0) - (shell?.inspector ? 60 : 0)) * zoom}px) scale(${zoom})`,
          transformOrigin: '0 0',
        }}
      >
      <svg className="orbit-map-svg" width={mapWidth} height={mapHeight} aria-hidden="true">
        <MapCoreBackdrop glow={glow} core={layout.core} scale={scale} />
        {layout.rings.map((ring) => (
          <circle key={ring.ms} cx={cx} cy={cy} r={ring.r} className="orbit-ring" />
        ))}

        <g filter={`url(#${glow})`}>
          {layout.clients.map((client) => (
            <path
              key={client.key}
              d={curvePath(client, layout.core)}
              className="orbit-edge client"
              style={{ strokeWidth: selected === `client:${client.key}` ? 2.6 : 1.2 + (client.sessions ?? 1) * 0.6 }}
              data-dim={focus && focus !== `client:${client.key}` ? '1' : undefined}
            />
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
          if (!server.connected) return null
          const packet = serverPacket(index, tone)
          return <MapParticle key={server.id} path={curvePath(layout.core, server)} tone={tone} kind="server" dur={packet.dur} begin={packet.begin} glow={glow} />
        })}

        {moonServer ? (
          <g className="orbit-spin moons" data-moon-ring={moonServer.id}>
            <circle cx={moonServer.x} cy={moonServer.y} r={46} className="orbit-moon-ring" />
            {[[-30, 4.5, '#67cbfa'], [90, 3.5, '#7dd3c7'], [210, 2.8, '#a5e8df']].map(([angle, r, color]) => {
              const point = polar(moonServer, 46, angle as number)
              return <circle key={angle} cx={point.x} cy={point.y} r={r as number} fill={color as string} filter={`url(#${glow})`} />
            })}
          </g>
        ) : null}
        <MapCoreDisc
          glow={glow}
          core={layout.core}
          arcs={layout.donut}
          colorOf={(id) => DONUT_COLORS[Math.max(0, layout.servers.findIndex((server) => server.id === id)) % DONUT_COLORS.length]}
          emphasized={selected ? new Set([selected]) : undefined}
        />
      </svg>

      <CoreHeartbeat x={cx} y={cy} />
      <button
        type="button"
        data-core
        className="orbit-core-hit"
        aria-label="Labby gateway"
        aria-pressed={selected === 'core'}
        title="labby-gateway"
        style={{ left: cx, top: cy }}
        onMouseEnter={() => setHolding(true)}
        onMouseLeave={() => setHolding(false)}
        onClick={() => open('core', (close) => <CoreInspector onClose={close} />)}
      />
      <span className="orbit-core-label" style={{ left: cx, top: cy + 66 }}>labby-gateway</span>
      <span className="orbit-core-meta" data-core-meta style={{ left: cx, top: cy + 82 }}>
        {totalKnown ? callsPerMinute(total) : '—'} calls a minute{typeof data.p50Ms === 'number' ? ` · usually ${formatLatency(data.p50Ms)}` : ''}
      </span>
      {layout.rings.map((ring) => {
        const label = polar(layout.core, ring.r, RING_LABEL_ANGLE)
        return <span key={ring.ms} className="orbit-ring-label" style={{ left: label.x, top: label.y - 6 }}>{ring.label}</span>
      })}

      {layout.clients.map((client) => {
        const size = Math.min(40, 9 + (client.sessions ?? 1) * 3)
        return (
          <button
            key={client.key}
            type="button"
            data-client={client.key}
            aria-pressed={selected === `client:${client.key}`}
            className="orbit-node sans"
            style={{ left: client.x, top: client.y }}
            data-dim={focus && focus !== `client:${client.key}` ? '1' : undefined}
            onMouseEnter={() => setHolding(true)}
            onMouseLeave={() => setHolding(false)}
            onClick={() => open(`client:${client.key}`, (close) => <ClientInspector clientKey={client.key} onClose={close} />)}
          >
            {clientLogoSlug(client.name) ? <ClientLogo name={client.name} /> : <span className="orbit-orb agent" style={{ width: size, height: size }} aria-hidden="true" />}
            {client.name}
            <small>{clientCounts ? (reads.calls === 'ready' ? clientCounts.get(client.name) ?? 0 : '—') : client.sessions ?? 1}{!clientCounts && data.clientsStale ? ' last read' : ''}</small>
          </button>
        )
      })}
      {layout.hidden > 0 ? (() => {
        // Idle servers past the cap collapse into one pill on the outer ring.
        const at = polar(layout.core, ORBIT_OFFLINE * scale, 75)
        const label = `+${layout.hidden} ${callsKnown ? 'idle' : 'more'} ${layout.hidden === 1 ? 'server' : 'servers'}`
        return mayOpen('/gateways')
          ? <Link href="/gateways" className="orbit-node sans orbit-idle-servers" data-hidden-servers style={{ left: at.x, top: at.y }}>{label}</Link>
          : <span className="orbit-node sans orbit-idle-servers" data-hidden-servers style={{ left: at.x, top: at.y, cursor: 'default' }}>{label}</span>
      })() : null}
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
            aria-label={serverLabel(server, callsKnown)}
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
                style={!server.connected ? { animationDuration: '3s' } : { animationDuration: `${packet.dur}s`, animationDelay: `${packet.begin}s` }}
              />
            </span>
            {server.name}
            <small>{!callsKnown ? (server.connected ? '—' : serverWord(server).toLowerCase()) : labels === 'rate' ? `${server.calls}/h` : !server.connected ? serverWord(server).toLowerCase() : typeof latency === 'number' ? formatLatency(latency) : `${server.calls} ${server.calls === 1 ? 'call' : 'calls'}`}</small>
          </button>
        )
      })}

      {moonServer && moons.length ? (
        <div
          className="orbit-moon"
          data-moon={moonServer.id}
          style={moonServer.x - cx < 170
            ? { left: moonServer.x + 60, top: moonServer.y - 20 }
            : { left: moonServer.x - 60, top: moonServer.y - 20, transform: 'translateX(-100%)' }}
        >
          <span className="orbit-moon-title">MOST-CALLED TOOLS</span>
          {moons.map((moon) => (
            <span key={moon.tool} className="orbit-moon-row"><span>{moon.tool}</span><small>{moon.calls.toLocaleString()}</small></span>
          ))}
        </div>
      ) : null}
      </div>

      {notes?.length && !shell?.phoenixDocked ? (
        <div className="orbit-map-notes" style={zoom < 1 ? { transform: `scale(${zoom})`, transformOrigin: '0 0' } : undefined}>
          {notes.map((note) => {
            const body = (
              <>
                <span className={`orbit-map-note-dot ${note.tone}`} aria-hidden="true" />
                <span className="orbit-map-note-text"><b>{note.title}</b><span>{note.meta}</span></span>
              </>
            )
            const server = note.serverId ? layout.servers.find((candidate) => candidate.id === note.serverId) : undefined
            return server
              ? <button key={note.id} type="button" className="orbit-glass orbit-map-note" data-map-note={note.id} onClick={() => { if (selected !== server.id) select(server) }}>{body}</button>
              : mayOpen(note.href)
                ? <Link key={note.id} href={note.href} className="orbit-glass orbit-map-note" data-map-note={note.id}>{body}</Link>
                : <div key={note.id} className="orbit-glass orbit-map-note" data-map-note={note.id}>{body}</div>
          })}
        </div>
      ) : null}

      <MapReadNotice reads={reads} error={data.error} onRetry={data.retry} stale={data.staleReads} corner={reads.servers !== 'failed'} />
      {!data.loading && reads.servers === 'ready' && data.servers.length === 0 ? (
        <div className="orbit-map-empty">
          <strong>No servers yet</strong>
          {mayOpen('/gateways') ? <Link href="/gateways">Add a server</Link> : null}
        </div>
      ) : null}

      {hero ? (
        <div className="orbit-hero" aria-live="polite" style={zoom < 1 ? { transform: `scale(${zoom})`, transformOrigin: '0 100%' } : undefined}>
          <span className="orbit-hero-num" key={totalKnown ? total : 'unknown'}>{totalKnown ? total.toLocaleString() : '—'}</span>
          <span className="orbit-hero-meta">
            {totalKnown && total === 1 ? 'call' : 'calls'} in the last hour · {reads.servers === 'ready' ? `${healthy} of ${data.servers.length} ${data.servers.length === 1 ? 'server' : 'servers'} connected` : 'servers not checked'}{totalKnown ? ` · ${callsPerMinute(total)}/min` : ''}
          </span>
          {callsKnown && (data.unlistedServerCalls ?? 0) > 0 ? (
            <span className="orbit-hero-meta">Includes {data.unlistedServerCalls!.toLocaleString()} {data.unlistedServerCalls === 1 ? 'call' : 'calls'} to servers not in this list</span>
          ) : null}
        </div>
      ) : null}
      {shell?.inspector || shell?.phoenixDocked || !hint ? null : <span className="orbit-map-hint">Closer = faster · bigger = busier · click any node</span>}
    </div>
  )
}

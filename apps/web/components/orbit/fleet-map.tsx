'use client'

import * as React from 'react'
import Link from 'next/link'
import { Bot, MonitorSmartphone, Server } from 'lucide-react'

import { useOptionalConsoleShell } from '@/components/console/console-shell-context'
import { devicePlatform, fleetHighlight, type FleetSelection } from '@/lib/fleet/fleet-model'
import { layoutFleetMap, type FleetEdge, type FleetLayers } from './fleet-map-layout'
import { DONUT_COLORS, MapCoreBackdrop, MapCoreDisc, MapParticle, MapReadNotice, callsPerMinute, serverLabel, serverLatency, serverTone, serverWord, useGlowId } from './gateway-map'
import { ORBIT_OFFLINE, curvePath, formatLatency, mapZoom, polar } from './map-geometry'
import { AgentInspector, DeviceInspector, ServerInspector } from './map-inspector'
import type { FleetMapData } from './use-fleet-map-data'
import { ALL_READ, mapReadBoth } from './use-gateway-map-data'
import { useMapSize } from './use-map-size'
import { useOrbitDrift } from './use-orbit-drift'
import { ClientLogo } from './client-logo'
import { clientLogoSlug } from './client-logo-slug'
import { CoreHeartbeat } from './orbit-backdrop'

/** The prototype's fleet ring is wider than the gateway's. */
const FLEET_RING = 430

const LAYER_CHIPS: Array<{ id: keyof FleetLayers; label: string; icon: typeof Bot }> = [
  { id: 'devices', label: 'Devices', icon: MonitorSmartphone },
  { id: 'agents', label: 'Agents', icon: Bot },
  { id: 'servers', label: 'Servers', icon: Server },
]

function edgeLit(edge: FleetEdge, lit: ReturnType<typeof fleetHighlight>): boolean {
  if (!lit) return true
  if (edge.kind === 'server') return Boolean(edge.ends.server && lit.servers.has(edge.ends.server))
  if (edge.kind === 'agent') return Boolean(edge.ends.agent && lit.agents.has(edge.ends.agent))
  return Boolean((edge.ends.agent && lit.agents.has(edge.ends.agent)) || (!edge.ends.agent && edge.ends.device && lit.devices.has(edge.ends.device)))
}

/**
 * Fleet mode of the Home map: devices (network origins) → agents (client
 * identities) → gateway core → servers. Selecting any node lights its whole
 * path in both directions and opens its inspector.
 */
export function FleetMap({ data, width, height }: { data: FleetMapData; width?: number; height?: number }) {
  const [ref, measured] = useMapSize()
  // The drawing lays out on a canvas at least the prototype's 1440×900 and
  // scales down to fit, so a small window zooms out instead of crowding.
  const zoom = mapZoom(width ?? measured.width, height ?? measured.height)
  const mapWidth = (width ?? measured.width) / zoom
  const mapHeight = (height ?? measured.height) / zoom
  const shell = useOptionalConsoleShell()
  const [layers, setLayers] = React.useState<FleetLayers>({ devices: true, agents: true, servers: true })
  const [selection, setSelection] = React.useState<FleetSelection | null>(null)
  const [holding, setHolding] = React.useState(false)
  // Escape closes the inspector in the shell; the node it described is let go with it.
  const closed = shell !== null && !shell.inspector
  React.useEffect(() => { if (closed) setSelection(null) }, [closed])
  const drift = useOrbitDrift(Boolean(selection) || holding)
  const layout = React.useMemo(() => layoutFleetMap(data.model, { width: mapWidth, height: mapHeight, layers, drift }), [data.model, mapWidth, mapHeight, layers, drift])
  const lit = React.useMemo(() => fleetHighlight(data.model, selection), [data.model, selection])

  const close = () => {
    setSelection(null)
    shell?.setInspector(null)
  }
  const select = (next: FleetSelection) => {
    if (selection?.kind === next.kind && selection.id === next.id) {
      close()
      return
    }
    setSelection(next)
    const Inspector = next.kind === 'device' ? DeviceInspector : next.kind === 'agent' ? AgentInspector : ServerInspector
    shell?.setInspector(<Inspector id={next.id} onClose={close} />)
  }
  const dim = (set: 'devices' | 'agents' | 'servers', id: string) => (lit && !lit[set].has(id) ? '1' : undefined)
  const reads = data.reads ?? ALL_READ
  const callsKnown = reads.calls === 'ready'
  const serverCalls = data.serverCalls ?? 'ready'
  const serverCallsKnown = serverCalls === 'ready'
  // Agents come from the client registry and from usage; without both the count is not known.
  const agentsKnown = callsKnown && reads.clients === 'ready'
  const counts = { devices: data.model.devices.length, agents: data.model.agents.length, servers: data.model.servers.length }
  const selectedDevice = selection?.kind === 'device' ? layout.devices.find((device) => device.id === selection.id) : undefined
  const selectedAgent = selection?.kind === 'agent' ? layout.agents.find((agent) => agent.id === selection.id) : undefined
  const totalCalls = data.model.agents.reduce((sum, agent) => sum + agent.calls, 0)
  const glow = useGlowId()
  const edgeTone = (edge: FleetEdge) => (edge.kind === 'server' ? serverTone(layout.servers.find((server) => server.id === edge.ends.server) ?? { connected: false, healthy: false }) : 'client')

  return (
    <div ref={ref} className="orbit-map" data-orbit-map="fleet">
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
        <MapCoreBackdrop glow={glow} core={layout.core} scale={layout.scale} ringRadius={FLEET_RING} />
        {layout.devices.map((device) => (
          <circle key={`moon:${device.id}`} cx={device.x} cy={device.y} r={layout.moonRadius} className="orbit-moon-ring" data-device-orbit={device.id} />
        ))}
        <g filter={`url(#${glow})`}>
          {layout.edges.map((edge) => (
            <path
              key={edge.id}
              d={curvePath(edge.from, edge.to)}
              className={`orbit-edge ${edgeTone(edge)}`}
              style={{ strokeWidth: ((1 + Math.min(edge.weight, 200) / 70) * (lit && edgeLit(edge, lit) ? 1.8 : 1)).toFixed(2) }}
              data-dim={edgeLit(edge, lit) ? undefined : '1'}
              data-lit={lit && edgeLit(edge, lit) ? '1' : undefined}
            />
          ))}
        </g>
        {layout.edges.map((edge, index) => {
          const tone = edgeTone(edge)
          if (!(edge.weight > 0) || tone === 'off' || tone === 'out' || !edgeLit(edge, lit)) return null
          return <MapParticle key={edge.id} path={curvePath(edge.from, edge.to)} tone={tone} kind={edge.kind} dur={1.5 + (index % 3) * 0.3} begin={index * 0.27} glow={glow} />
        })}
        <MapCoreDisc
          glow={glow}
          core={layout.core}
          arcs={layout.donut}
          colorOf={(_, index) => DONUT_COLORS[index % DONUT_COLORS.length]}
          emphasized={lit ? new Set(layout.donut.filter((arc) => lit.agents.has(arc.id)).map((arc) => arc.id)) : undefined}
        />
      </svg>

      <CoreHeartbeat x={layout.core.x} y={layout.core.y} />
      <span className="orbit-core-label" style={{ left: layout.core.x, top: layout.core.y + 66 }}>labby-gateway</span>
      <span className="orbit-core-meta" style={{ left: layout.core.x, top: layout.core.y + 82 }}>{callsKnown ? callsPerMinute(totalCalls) : '—'} calls a minute</span>

      {layout.servers.length ? (() => {
        const top = layout.servers.reduce((highest, server) => (server.y < highest.y ? server : highest))
        return <span className="orbit-column-label" style={{ left: top.x, top: top.y - 40 }}>Servers</span>
      })() : null}

      {layout.devices.map((device) => (
        <button
          key={device.id}
          type="button"
          data-device={device.id}
          aria-label={`${device.label}, ${device.agentIds.length} agents, ${callsKnown ? `${device.calls} calls` : 'call count unknown'}`}
          aria-pressed={selection?.kind === 'device' && selection.id === device.id}
          data-dim={dim('devices', device.id)}
          data-lit={lit?.devices.has(device.id) ? '1' : undefined}
          className="orbit-node sans device"
          style={{ left: device.x, top: device.y, boxShadow: `0 0 ${(8 + 22 * device.glow).toFixed(0)}px color-mix(in srgb, var(--aurora-accent-primary) ${Math.round(12 + 38 * device.glow)}%, transparent)` }}
          onClick={() => select({ kind: 'device', id: device.id })}
          onMouseEnter={() => setHolding(true)}
          onMouseLeave={() => setHolding(false)}
        >
          <MonitorSmartphone size={16} strokeWidth={1.7} aria-hidden="true" />
          <span className="orbit-device-text">
            <span>{device.label}</span>
            <small>{[devicePlatform(device.userAgents), `${device.agentIds.length} ${device.agentIds.length === 1 ? 'agent' : 'agents'}`, device.calls ? `${device.calls}/h` : null].filter(Boolean).join(' · ')}</small>
          </span>
        </button>
      ))}

      {layout.agents.map((agent) => (
        <button
          key={agent.id}
          type="button"
          data-agent={agent.id}
          aria-label={`${agent.label}, ${callsKnown ? `${agent.calls} calls` : 'call count unknown'}`}
          aria-pressed={selection?.kind === 'agent' && selection.id === agent.id}
          data-dim={dim('agents', agent.id)}
          data-lit={lit?.agents.has(agent.id) ? '1' : undefined}
          className="orbit-node sans"
          style={{ left: agent.x, top: agent.y }}
          onClick={() => select({ kind: 'agent', id: agent.id })}
          onMouseEnter={() => setHolding(true)}
          onMouseLeave={() => setHolding(false)}
        >
          {clientLogoSlug(agent.label) ? <ClientLogo name={agent.label} /> : <span className={`orbit-orb agent${agent.deviceId === 'local' ? ' pink' : ''}`} style={{ width: agent.r * 2, height: agent.r * 2 }} />}
          {agent.label}
          <small>{callsKnown ? agent.calls : '—'} calls</small>
        </button>
      ))}

      {layout.servers.map((server, index) => (
        <button
          key={server.id}
          type="button"
          data-server={server.id}
          aria-label={serverLabel(server, serverCallsKnown)}
          aria-pressed={selection?.kind === 'server' && selection.id === server.id}
          data-dim={dim('servers', server.id)}
          data-lit={lit?.servers.has(server.id) ? '1' : undefined}
          className={`orbit-node ${serverTone(server)}`}
          style={{ left: server.x, top: server.y }}
          onClick={() => select({ kind: 'server', id: server.id })}
          onMouseEnter={() => setHolding(true)}
          onMouseLeave={() => setHolding(false)}
        >
          <span className={`orbit-orb ${serverTone(server)}`} style={{ width: server.r * 2, height: server.r * 2 }}>
            <span
              className={`orbit-ripple ${serverTone(server)}`}
              data-ripple
              style={!server.connected ? { animationDuration: '3s' } : { animationDuration: `${1.5 + (index % 3) * 0.3}s`, animationDelay: `${index * 0.27}s` }}
            />
          </span>
          {server.name}
          <small>{server.connected ? (!serverCallsKnown ? '—' : typeof serverLatency(server) === 'number' ? formatLatency(serverLatency(server)!) : `${server.calls} calls`) : serverWord(server).toLowerCase()}</small>
        </button>
      ))}

      {layout.hiddenServers > 0 ? (() => {
        const at = polar(layout.core, ORBIT_OFFLINE * layout.scale, 75)
        return (
          <Link href="/gateways" className="orbit-node sans orbit-idle-servers" data-hidden-servers style={{ left: at.x, top: at.y }}>
            +{layout.hiddenServers} {serverCallsKnown ? 'idle' : 'more'} {layout.hiddenServers === 1 ? 'server' : 'servers'}
          </Link>
        )
      })() : null}
      {selectedDevice ? (
        <div className="orbit-moon" data-callout style={{ left: selectedDevice.x - 60, top: selectedDevice.y + 32 }}>
          <small>AGENTS ON THIS DEVICE</small>
          {data.model.agents.filter((agent) => agent.deviceId === selectedDevice.id).slice(0, 6).map((agent) => (
            <span key={agent.id}>{agent.label} <small>{callsKnown ? agent.calls : '—'} calls</small></span>
          ))}
        </div>
      ) : null}
      </div>
      {selectedAgent ? (
        <div className="orbit-moon" data-callout style={{ left: 66, top: 112 }}>
          <small>{selectedAgent.label.toUpperCase()} IS CALLING</small>
          {selectedAgent.servers.length
            ? selectedAgent.servers.slice(0, 6).map((server) => <span key={server.upstream}>{server.upstream} <small>{server.calls}/h</small></span>)
            : <span><small>{callsKnown && reads.servers === 'ready' ? 'No calls in the last hour' : 'Calls are not known'}</small></span>}
        </div>
      ) : null}

      {shell?.phoenixDocked ? null : <div className="orbit-map-modes" role="group" aria-label="What the map shows" style={{ top: 140 }}>
        {LAYER_CHIPS.map((chip) => {
          const Icon = chip.icon
          return (
            <button
              key={chip.id}
              type="button"
              className="orbit-chip"
              data-layer={chip.id}
              aria-pressed={layers[chip.id]}
              onClick={() => setLayers((current) => ({ ...current, [chip.id]: !current[chip.id] }))}
            >
              <Icon size={14} strokeWidth={1.8} aria-hidden="true" />
              {chip.label}
              <b style={{ color: 'var(--aurora-text-primary)' }}>{(chip.id === 'servers' ? reads.servers === 'ready' : agentsKnown) ? counts[chip.id] : '—'}{chip.id !== 'servers' && agentsKnown && data.clientsStale ? ' last read' : ''}</b>
            </button>
          )
        })}
      </div>}

      <MapReadNotice reads={{ ...reads, calls: mapReadBoth(reads.calls, serverCalls) }} error={data.error} onRetry={data.retry} stale={data.staleReads} corner={counts.devices > 0 || counts.servers > 0 || agentsKnown} />
      {!data.loading && agentsKnown && counts.devices === 0 ? (
        <div className="orbit-map-empty">
          <strong>{data.clientsStale ? 'No apps when Labby last looked' : 'No apps in the last hour'}</strong>
          <span>Devices appear when an app on them uses Labby.</span>
        </div>
      ) : null}

      <div className="orbit-hero" aria-live="polite">
        <span className="orbit-hero-num" key={agentsKnown ? counts.agents : 'unknown'}>{agentsKnown ? counts.agents : '—'} {counts.agents === 1 ? 'agent' : 'agents'}</span>
        <span className="orbit-hero-meta">
          on {agentsKnown ? counts.devices : '—'} {counts.devices === 1 ? 'device' : 'devices'} · reaching {callsKnown && reads.servers === 'ready' ? new Set(data.model.links.map((link) => link.upstream)).size : '—'} servers · {callsKnown ? totalCalls.toLocaleString() : '—'} calls in the last hour{data.truncated ? ' · busiest 500 shown' : ''}{data.clientsStale ? ' · app counts from the last read' : ''}
        </span>
      </div>
      {shell?.inspector || shell?.phoenixDocked ? null : <span className="orbit-map-hint">Bigger = busier · closer = faster · click anything to trace it</span>}
    </div>
  )
}

'use client'

import * as React from 'react'
import { Bot, MonitorSmartphone, Server } from 'lucide-react'

import { useOptionalConsoleShell } from '@/components/console/console-shell-context'
import { devicePlatform, fleetHighlight, type FleetSelection } from '@/lib/fleet/fleet-model'
import { layoutFleetMap, type FleetEdge, type FleetLayers } from './fleet-map-layout'
import { DONUT_COLORS, MapCoreBackdrop, MapCoreDisc, MapParticle, callsPerMinute, serverLabel, serverTone, useGlowId } from './gateway-map'
import { curvePath } from './map-geometry'
import { AgentInspector, DeviceInspector, ServerInspector } from './map-inspector'
import type { FleetMapData } from './use-fleet-map-data'
import { useMapSize } from './use-map-size'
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
  const mapWidth = width ?? measured.width
  const mapHeight = height ?? measured.height
  const shell = useOptionalConsoleShell()
  const [layers, setLayers] = React.useState<FleetLayers>({ devices: true, agents: true, servers: true })
  const [selection, setSelection] = React.useState<FleetSelection | null>(null)
  const layout = React.useMemo(() => layoutFleetMap(data.model, { width: mapWidth, height: mapHeight, layers }), [data.model, mapWidth, mapHeight, layers])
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
  const counts = { devices: data.model.devices.length, agents: data.model.agents.length, servers: data.model.servers.length }
  const selectedDevice = selection?.kind === 'device' ? layout.devices.find((device) => device.id === selection.id) : undefined
  const selectedAgent = selection?.kind === 'agent' ? layout.agents.find((agent) => agent.id === selection.id) : undefined
  const totalCalls = data.model.agents.reduce((sum, agent) => sum + agent.calls, 0)
  const glow = useGlowId()
  const edgeTone = (edge: FleetEdge) => (edge.kind === 'server' ? serverTone(layout.servers.find((server) => server.id === edge.ends.server) ?? { connected: false, healthy: false }) : 'client')

  return (
    <div ref={ref} className="orbit-map" data-orbit-map="fleet">
      <svg className="orbit-map-svg" width={mapWidth} height={mapHeight} aria-hidden="true">
        <MapCoreBackdrop glow={glow} core={layout.core} scale={layout.scale} ringRadius={FLEET_RING} />
        <g filter={`url(#${glow})`}>
          {layout.edges.map((edge) => (
            <path
              key={edge.id}
              d={curvePath(edge.from, edge.to)}
              className={`orbit-edge ${edgeTone(edge)}`}
              style={{ strokeWidth: (1 + Math.min(edge.weight, 200) / 70).toFixed(2) }}
              data-dim={edgeLit(edge, lit) ? undefined : '1'}
            />
          ))}
        </g>
        {layout.edges.map((edge, index) => {
          const tone = edgeTone(edge)
          if (!(edge.weight > 0) || tone === 'off' || !edgeLit(edge, lit)) return null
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
      <span className="orbit-core-meta" style={{ left: layout.core.x, top: layout.core.y + 82 }}>{callsPerMinute(totalCalls)} calls/min</span>

      {layout.devices.length ? <span className="orbit-column-label" style={{ left: layout.devices[0].x, top: layout.devices[0].y - 56 }}>Devices</span> : null}
      {layout.agents.length ? <span className="orbit-column-label" style={{ left: layout.agents[0].x, top: layout.agents[0].y - 44 }}>Agents</span> : null}

      {layout.devices.map((device) => (
        <button
          key={device.id}
          type="button"
          data-device={device.id}
          aria-label={`${device.label}, ${device.agentIds.length} agents, ${device.calls} calls`}
          aria-pressed={selection?.kind === 'device' && selection.id === device.id}
          data-dim={dim('devices', device.id)}
          className="orbit-node sans device"
          style={{ left: device.x, top: device.y, boxShadow: `0 0 ${(8 + 22 * device.glow).toFixed(0)}px color-mix(in srgb, var(--aurora-accent-primary) ${Math.round(12 + 38 * device.glow)}%, transparent)` }}
          onClick={() => select({ kind: 'device', id: device.id })}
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
          aria-label={`${agent.label}, ${agent.calls} calls`}
          aria-pressed={selection?.kind === 'agent' && selection.id === agent.id}
          data-dim={dim('agents', agent.id)}
          className="orbit-node sans"
          style={{ left: agent.x, top: agent.y }}
          onClick={() => select({ kind: 'agent', id: agent.id })}
        >
          <span className={`orbit-orb agent${agent.deviceId === 'local' ? ' pink' : ''}`} style={{ width: agent.r * 2, height: agent.r * 2 }} />
          {agent.label}
          <small>{agent.calls} calls</small>
        </button>
      ))}

      {layout.servers.map((server) => (
        <button
          key={server.id}
          type="button"
          data-server={server.id}
          aria-label={serverLabel(server)}
          aria-pressed={selection?.kind === 'server' && selection.id === server.id}
          data-dim={dim('servers', server.id)}
          className={`orbit-node ${serverTone(server)}`}
          style={{ left: server.x, top: server.y }}
          onClick={() => select({ kind: 'server', id: server.id })}
        >
          <span className={`orbit-orb ${serverTone(server)}`} style={{ width: server.r * 2, height: server.r * 2 }} />
          {server.name}
        </button>
      ))}

      {selectedDevice ? (
        <div className="orbit-moon" data-callout style={{ left: selectedDevice.x - 60, top: selectedDevice.y + 32 }}>
          <small>AGENTS ON THIS DEVICE</small>
          {data.model.agents.filter((agent) => agent.deviceId === selectedDevice.id).slice(0, 6).map((agent) => (
            <span key={agent.id}>{agent.label} <small>{agent.calls} calls</small></span>
          ))}
        </div>
      ) : null}
      {selectedAgent ? (
        <div className="orbit-moon" data-callout style={{ left: 66, top: 112 }}>
          <small>{selectedAgent.label.toUpperCase()} IS CALLING</small>
          {selectedAgent.servers.length
            ? selectedAgent.servers.slice(0, 6).map((server) => <span key={server.upstream}>{server.upstream} <small>{server.calls}/h</small></span>)
            : <span><small>No calls in the last hour</small></span>}
        </div>
      ) : null}

      <div className="orbit-map-modes" role="group" aria-label="Fleet layers" style={{ top: 140 }}>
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
              <b style={{ color: 'var(--aurora-text-primary)' }}>{counts[chip.id]}</b>
            </button>
          )
        })}
      </div>

      {!data.loading && counts.devices === 0 ? (
        <div className="orbit-map-empty">
          <strong>No clients in the last hour</strong>
          <span>Devices appear when an MCP client calls this gateway.</span>
        </div>
      ) : null}

      <div className="orbit-hero" aria-live="polite">
        <span className="orbit-hero-num" key={counts.agents}>{counts.agents} {counts.agents === 1 ? 'agent' : 'agents'}</span>
        <span className="orbit-hero-meta">
          on {counts.devices} {counts.devices === 1 ? 'device' : 'devices'} · reaching {new Set(data.model.links.map((link) => link.upstream)).size} servers · {totalCalls.toLocaleString()} calls in the last hour{data.truncated ? ' · busiest 500 shown' : ''}
        </span>
      </div>
      <span className="orbit-map-hint">Bigger = busier · closer = faster · click anything to trace it</span>
    </div>
  )
}

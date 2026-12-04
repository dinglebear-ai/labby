'use client'

import * as React from 'react'
import Link from 'next/link'
import { X } from 'lucide-react'

import { useGatewayMapData } from './use-gateway-map-data'
import { useFleetMapData } from './use-fleet-map-data'

export function InspectorFrame({
  eyebrow,
  title,
  onClose,
  children,
}: {
  eyebrow: string
  title: string
  onClose: () => void
  children: React.ReactNode
}) {
  return (
    <div className="orbit-inspector-body">
      <div className="orbit-inspector-head">
        <div style={{ minWidth: 0 }}>
          <div className="orbit-eyebrow">{eyebrow}</div>
          <h2 className="orbit-inspector-title">{title}</h2>
        </div>
        <button type="button" className="orbit-icon-btn" aria-label="Close inspector" onClick={onClose}>
          <X size={16} strokeWidth={1.8} aria-hidden="true" />
        </button>
      </div>
      {children}
    </div>
  )
}

export function InspectorField({ label, value }: { label: string; value: React.ReactNode }) {
  return (
    <div className="orbit-field">
      <dt>{label}</dt>
      <dd>{value}</dd>
    </div>
  )
}

/** Live server details: reads the same SWR data as the map, so it stays current. */
export function ServerInspector({ id, onClose }: { id: string; onClose: () => void }) {
  const data = useGatewayMapData()
  const server = data.servers.find((candidate) => candidate.id === id)
  const gateway = data.gateways.find((candidate) => candidate.id === id)
  const slowest = data.slowest.filter((tool) => tool.upstream === server?.name).slice(0, 3)
  if (!server) {
    return (
      <InspectorFrame eyebrow="Server" title="Not found" onClose={onClose}>
        <p className="orbit-muted">This server is no longer configured.</p>
      </InspectorFrame>
    )
  }
  const status = gateway?.status
  return (
    <InspectorFrame eyebrow="Server" title={server.name} onClose={onClose}>
      <div className="orbit-big">
        <span>{server.calls.toLocaleString()}</span>
        <small>calls in the last hour{server.failed ? ` · ${server.failed} failed` : ''}</small>
      </div>
      <dl className="orbit-fields">
        <InspectorField label="Connection" value={server.connected ? (server.healthy ? 'Connected' : 'Connected, unhealthy') : 'Offline'} />
        <InspectorField label="Average latency" value={typeof server.avgMs === 'number' ? `${server.avgMs} ms` : 'No calls'} />
        <InspectorField label="Tools exposed" value={status ? `${status.exposed_tool_count} of ${status.discovered_tool_count}` : '—'} />
        {status?.protocol_version ? <InspectorField label="Protocol" value={status.protocol_version} /> : null}
        {status?.last_error ? <InspectorField label="Last error" value={status.last_error} /> : null}
      </dl>
      {slowest.length ? (
        <div className="orbit-list">
          <div className="orbit-eyebrow">Slowest tools</div>
          {slowest.map((tool) => (
            <div key={tool.tool} className="orbit-list-row"><span>{tool.tool}</span><small>{tool.avgMs} ms</small></div>
          ))}
        </div>
      ) : null}
      <Link className="orbit-inspector-link" href={`/gateway?id=${encodeURIComponent(server.id)}`}>Open server</Link>
    </InspectorFrame>
  )
}

/** A network origin and the agents seen from it. */
export function DeviceInspector({ id, onClose }: { id: string; onClose: () => void }) {
  const { model } = useFleetMapData()
  const device = model.devices.find((candidate) => candidate.id === id)
  if (!device) {
    return (
      <InspectorFrame eyebrow="Device" title="No longer seen" onClose={onClose}>
        <p className="orbit-muted">No client from this origin is in the last hour or the client registry.</p>
      </InspectorFrame>
    )
  }
  const agents = model.agents.filter((agent) => agent.deviceId === device.id)
  const reaching = [...new Set(agents.flatMap((agent) => agent.servers.map((server) => server.upstream)))]
  const oauth = [...new Set(agents.map((agent) => agent.authorizedClientId).filter(Boolean))]
  return (
    <InspectorFrame eyebrow="Device" title={device.label} onClose={onClose}>
      <div className="orbit-big">
        <span>{device.calls.toLocaleString()}</span>
        <small>calls in the last hour</small>
      </div>
      <dl className="orbit-fields">
        <InspectorField label="Network origin" value={device.origin} />
        {device.userAgents.length ? <InspectorField label="User agents" value={device.userAgents.join(', ')} /> : null}
        {oauth.length ? <InspectorField label="OAuth clients" value={oauth.join(', ')} /> : null}
        <InspectorField label="Reaching" value={reaching.length ? reaching.join(', ') : 'No calls'} />
      </dl>
      <div className="orbit-list">
        <div className="orbit-eyebrow">Agents on this device</div>
        {agents.map((agent) => (
          <div key={agent.id} className="orbit-list-row"><span>{agent.label}{agent.version ? ` ${agent.version}` : ''}</span><small>{agent.calls} calls</small></div>
        ))}
      </div>
      <Link className="orbit-inspector-link" href="/usage">Open activity</Link>
    </InspectorFrame>
  )
}

/** One client identity on one origin and the servers it calls. */
export function AgentInspector({ id, onClose }: { id: string; onClose: () => void }) {
  const { model } = useFleetMapData()
  const agent = model.agents.find((candidate) => candidate.id === id)
  if (!agent) {
    return (
      <InspectorFrame eyebrow="Agent" title="No longer seen" onClose={onClose}>
        <p className="orbit-muted">This client is not in the last hour or the client registry.</p>
      </InspectorFrame>
    )
  }
  const device = model.devices.find((candidate) => candidate.id === agent.deviceId)
  const servers = new Map(model.servers.map((server) => [server.name, server]))
  return (
    <InspectorFrame eyebrow="Agent" title={agent.label} onClose={onClose}>
      <div className="orbit-big">
        <span>{agent.calls.toLocaleString()}</span>
        <small>calls in the last hour</small>
      </div>
      <dl className="orbit-fields">
        <InspectorField label="Device" value={device?.label ?? agent.deviceId} />
        {agent.version ? <InspectorField label="Version" value={agent.version} /> : null}
        {agent.subjectTag ? <InspectorField label="Subject" value={agent.subjectTag} /> : null}
        {agent.authorizedClientId ? <InspectorField label="OAuth client" value={agent.authorizedClientId} /> : null}
        {agent.lastSeenAt ? <InspectorField label="Last seen" value={new Date(agent.lastSeenAt).toLocaleString()} /> : null}
      </dl>
      <div className="orbit-list">
        <div className="orbit-eyebrow">Calling</div>
        {agent.servers.length ? agent.servers.map((server) => {
          const known = servers.get(server.upstream)
          return (
            <div key={server.upstream} className="orbit-list-row">
              {known ? <Link href={`/gateway?id=${encodeURIComponent(known.id)}`}>{server.upstream}</Link> : <span>{server.upstream}</span>}
              <small>{server.calls} calls</small>
            </div>
          )
        }) : <p className="orbit-muted">No calls in the last hour.</p>}
      </div>
      <Link className="orbit-inspector-link" href="/usage">Open activity</Link>
    </InspectorFrame>
  )
}

'use client'

import * as React from 'react'
import Link from 'next/link'
import { X } from 'lucide-react'

import { useGatewayMapData } from './use-gateway-map-data'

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

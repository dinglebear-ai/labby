'use client'

import Link from 'next/link'
import { Bot } from 'lucide-react'

import { AppHeader } from '@/components/app-header'
import { OrbitCellName, OrbitPageHead, OrbitTable, type OrbitColumn } from '@/components/orbit/orbit-page'
import type { FleetAgent } from '@/lib/fleet/fleet-model'
import { useFleetMapData } from './use-fleet-map-data'

/**
 * The Devices page's sheet, for when the map is not showing (narrow screens, or the
 * sheet opened from the dock): the same agents as a table.
 */
export function FleetSheet() {
  const { model, loading } = useFleetMapData()
  const devices = new Map(model.devices.map((device) => [device.id, device.label]))
  const columns: OrbitColumn<FleetAgent>[] = [
    { id: 'agent', label: 'Agent', width: '1.4fr', render: (agent) => <OrbitCellName icon={<Bot />} tone="pink">{agent.label}</OrbitCellName> },
    { id: 'device', label: 'Device', width: '1fr', render: (agent) => <span className="orbit-mono">{devices.get(agent.deviceId) ?? agent.deviceId}</span> },
    { id: 'calls', label: 'Calls 1h', width: '.6fr', render: (agent) => agent.calls },
    { id: 'servers', label: 'Servers', width: '1.4fr', render: (agent) => <span className="orbit-muted">{agent.servers.map((server) => server.upstream).join(', ') || '—'}</span> },
    { id: 'seen', label: 'Last seen', width: '.9fr', render: (agent) => (agent.lastSeenAt ? new Date(agent.lastSeenAt).toLocaleTimeString() : '—') },
  ]
  return (
    <div className="orbit-page">
      <AppHeader breadcrumbs={[{ label: 'Devices' }]} />
      <OrbitPageHead
        eyebrow="Workspace"
        title="Devices"
        sub="Devices, the agents running on them, and the servers they reach. Close this sheet for the live map."
        actions={<Link href="/settings/devices/" className="orbit-btn orbit-btn-outline">Add a device</Link>}
      />
      <OrbitTable
        columns={columns}
        rows={model.agents}
        rowKey={(agent) => agent.id}
        empty={loading ? 'Loading the fleet…' : 'No clients have called this gateway in the last hour.'}
      />
    </div>
  )
}

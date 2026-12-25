'use client'

import { Bot } from 'lucide-react'

import { AppHeader } from '@/components/app-header'
import { OrbitBanner, OrbitButton, OrbitCellName, OrbitPageHead, OrbitTable, type OrbitColumn } from '@/components/orbit/orbit-page'
import type { FleetAgent } from '@/lib/fleet/fleet-model'
import { useFleetMapData } from './use-fleet-map-data'
import { ALL_READ, unreadTitle } from './use-gateway-map-data'

/**
 * The Devices page's sheet, for when the map is not showing (narrow screens, or the
 * sheet opened from the dock): the same agents as a table.
 */
export function FleetSheet() {
  const { model, loading, error, reads = ALL_READ, retry } = useFleetMapData()
  const unread = unreadTitle(reads)
  const callsKnown = reads.calls === 'ready'
  const devices = new Map(model.devices.map((device) => [device.id, device.label]))
  const columns: OrbitColumn<FleetAgent>[] = [
    { id: 'agent', label: 'Agent', width: '1.4fr', render: (agent) => <OrbitCellName icon={<Bot />} tone="pink">{agent.label}</OrbitCellName> },
    { id: 'device', label: 'Device', width: '1fr', render: (agent) => <span className="orbit-mono">{devices.get(agent.deviceId) ?? agent.deviceId}</span> },
    { id: 'calls', label: 'Calls 1h', width: '.6fr', render: (agent) => (callsKnown ? agent.calls : '—') },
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
      />
      {unread ? <OrbitBanner title={`${unread}.`} action={<OrbitButton onClick={retry}>Retry</OrbitButton>}>{error?.message}</OrbitBanner> : null}
      <OrbitTable
        columns={columns}
        rows={model.agents}
        rowKey={(agent) => agent.id}
        empty={reads.clients === 'failed' || reads.calls === 'failed' ? 'Clients could not be read.' : loading ? 'Loading the fleet…' : 'No clients have called this gateway in the last hour.'}
      />
    </div>
  )
}

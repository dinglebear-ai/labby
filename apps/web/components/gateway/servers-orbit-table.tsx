'use client'

import * as React from 'react'
import { useRouter } from 'next/navigation'
import { MoreHorizontal, Server } from 'lucide-react'

import { OrbitBadge, OrbitCellName, OrbitMeter, OrbitTable, type OrbitColumn, type OrbitTone } from '@/components/orbit/orbit-page'
import { DropdownMenu, DropdownMenuContent, DropdownMenuItem, DropdownMenuSeparator, DropdownMenuTrigger } from '@/components/ui/dropdown-menu'
import { connectionAge } from '@/components/dashboard/runtime-panels'
import { useDashboardMetrics } from '@/lib/hooks/use-dashboard-metrics'
import { describeGatewayOperationalState } from '@/lib/gateway-operational-state'
import type { Gateway } from '@/lib/types/gateway'
import type { UpstreamUsage } from '@/lib/types/metrics'

export type ServerStatusChip = 'all' | 'connected' | 'degraded' | 'offline'

/** One label and tone per server, as the prototype's status column shows it. */
export function serverStatus(gateway: Gateway): { label: string; tone: OrbitTone; chip: Exclude<ServerStatusChip, 'all'> | 'disabled' } {
  const state = describeGatewayOperationalState(gateway)
  if (state.kind === 'disabled') return { label: 'Disabled', tone: 'neutral', chip: 'disabled' }
  if (state.kind === 'disconnected') return { label: 'Offline', tone: 'error', chip: 'offline' }
  if (state.kind === 'healthy') return { label: 'Connected', tone: 'success', chip: 'connected' }
  if (state.kind === 'discovering') return { label: 'Discovering', tone: 'accent', chip: 'connected' }
  if (state.kind === 'idle') return { label: 'Idle', tone: 'neutral', chip: 'connected' }
  return { label: 'Degraded', tone: 'warn', chip: 'degraded' }
}

type ServerRow = { gateway: Gateway; usage?: UpstreamUsage; status: ReturnType<typeof serverStatus> }

/**
 * The Servers table from the Orbit prototype: name, transport, status, tools
 * exposed of discovered, traffic over the last hour, average latency and
 * process age. Rows open the server; the trailing menu keeps every row action.
 */
export function ServersOrbitTable({
  gateways,
  onEdit,
  onTest,
  onReload,
  onToggleEnabled,
  onDelete,
}: {
  gateways: Gateway[]
  onEdit: (gateway: Gateway) => void
  onTest: (gateway: Gateway) => void
  onReload: (gateway: Gateway) => void
  onToggleEnabled: (gateway: Gateway) => void
  onDelete: (gateway: Gateway) => void
}) {
  const router = useRouter()
  const metrics = useDashboardMetrics('1h')
  const usage = React.useMemo(() => new Map((metrics.data?.upstreams ?? []).map((row) => [row.name, row])), [metrics.data?.upstreams])
  const rows: ServerRow[] = gateways.map((gateway) => ({ gateway, usage: usage.get(gateway.name), status: serverStatus(gateway) }))
  const maxCalls = rows.reduce((max, row) => Math.max(max, row.usage?.calls ?? 0), 0)

  const columns: OrbitColumn<ServerRow>[] = [
    { id: 'server', label: 'Server', width: '1.5fr', render: (row) => <OrbitCellName icon={<Server />} tone="warn" mono>{serverName(row.gateway)}</OrbitCellName> },
    { id: 'transport', label: 'Transport', width: '.7fr', render: (row) => <span className="orbit-muted">{row.gateway.transport === 'in_process' ? 'built-in' : row.gateway.transport}</span> },
    { id: 'status', label: 'Status', width: '1fr', render: (row) => <OrbitBadge tone={row.status.tone} pulse={row.status.label === 'Discovering'}>{row.status.label}</OrbitBadge> },
    { id: 'tools', label: 'Tools', width: '.7fr', render: (row) => `${row.gateway.status?.exposed_tool_count ?? 0} / ${row.gateway.status?.discovered_tool_count ?? 0}` },
    { id: 'traffic', label: 'Calls 1h', width: '1fr', render: (row) => (
      <span style={{ display: 'inline-flex', alignItems: 'center', gap: 10 }}>
        <OrbitMeter value={row.usage?.calls ?? 0} max={maxCalls} tone={row.status.tone === 'warn' ? 'warn' : 'accent'} />
        <span className="orbit-muted">{row.usage?.calls ?? 0}</span>
      </span>
    ) },
    { id: 'latency', label: 'Avg', width: '.7fr', render: (row) => (typeof row.usage?.avgMs === 'number' ? formatMs(row.usage.avgMs) : <span className="orbit-muted">—</span>) },
    { id: 'age', label: 'Up', width: '.7fr', render: (row) => (typeof row.gateway.status?.age_seconds === 'number' ? connectionAge(row.gateway.status.age_seconds) : <span className="orbit-muted">—</span>) },
  ]

  return (
    <OrbitTable
      columns={columns}
      rows={rows}
      rowKey={(row) => row.gateway.id}
      rowLabel={(row) => `${serverName(row.gateway)}, ${row.status.label}`}
      onOpen={(row) => router.push(`/gateway?id=${encodeURIComponent(row.gateway.id)}`)}
      trailing={(row) => (
        <DropdownMenu>
          <DropdownMenuTrigger asChild>
            <button type="button" className="orbit-icon-btn" aria-label={`Actions for ${serverName(row.gateway)}`}>
              <MoreHorizontal size={16} aria-hidden="true" />
            </button>
          </DropdownMenuTrigger>
          <DropdownMenuContent align="end">
            <DropdownMenuItem onClick={() => router.push(`/gateway?id=${encodeURIComponent(row.gateway.id)}`)}>Open</DropdownMenuItem>
            <DropdownMenuItem onClick={() => onEdit(row.gateway)}>Edit</DropdownMenuItem>
            <DropdownMenuItem onClick={() => onTest(row.gateway)}>Test connection</DropdownMenuItem>
            <DropdownMenuItem onClick={() => onReload(row.gateway)}>Reload</DropdownMenuItem>
            <DropdownMenuItem onClick={() => onToggleEnabled(row.gateway)}>{row.gateway.enabled === false ? 'Enable' : 'Disable'}</DropdownMenuItem>
            <DropdownMenuSeparator />
            <DropdownMenuItem variant="destructive" onClick={() => onDelete(row.gateway)}>Remove</DropdownMenuItem>
          </DropdownMenuContent>
        </DropdownMenu>
      )}
    />
  )
}

function formatMs(ms: number): string {
  return ms >= 1000 ? `${(ms / 1000).toFixed(1)} s` : `${Math.round(ms)} ms`
}

/** The prototype lists servers by their configured identifier, in mono. */
function serverName(gateway: Gateway): string {
  return gateway.display_name || gateway.name
}
